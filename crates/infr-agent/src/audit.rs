//! A static audit of the eBPF programs compiled into the agent.
//!
//! It reads the embedded objects themselves, with no kernel involved, and checks two things for
//! every program the loader would send to the kernel: that it is of a type that can only observe,
//! and that it calls no helper that changes anything. A system-call trace of the agent cannot
//! see what its programs do inside the kernel. This can.

use infr_bpf::obi::{LOADABLE_SECTIONS, LOADED_NEVER_ATTACHED};
use serde::Serialize;

/// Program types that can only observe: they hang on a kernel or user function, or on a tracepoint.
/// The writable raw tracepoint, `raw_tp.w`, is a different type and is not in this list.
const OBSERVING_TYPES: &[&str] = &["kprobe", "kretprobe", "tracepoint", "raw_tp", "raw_tracepoint", "uprobe", "uretprobe"];

/// Helpers that write to user memory, change a return value, signal a process, or rewrite,
/// redirect or resize a packet. IDs are from `enum bpf_func_id` in the kernel's `bpf.h`.
const FORBIDDEN_HELPERS: &[(i32, &str)] = &[
    (9, "bpf_skb_store_bytes"),
    (10, "bpf_l3_csum_replace"),
    (11, "bpf_l4_csum_replace"),
    (13, "bpf_clone_redirect"),
    (18, "bpf_skb_vlan_push"),
    (19, "bpf_skb_vlan_pop"),
    (21, "bpf_skb_set_tunnel_key"),
    (23, "bpf_redirect"),
    (31, "bpf_skb_change_proto"),
    (32, "bpf_skb_change_type"),
    (36, "bpf_probe_write_user"),
    (38, "bpf_skb_change_tail"),
    (43, "bpf_skb_change_head"),
    (44, "bpf_xdp_adjust_head"),
    (49, "bpf_setsockopt"),
    (50, "bpf_skb_adjust_room"),
    (51, "bpf_redirect_map"),
    (52, "bpf_sk_redirect_map"),
    (58, "bpf_override_return"),
    (59, "bpf_sock_ops_cb_flags_set"),
    (60, "bpf_msg_redirect_map"),
    (65, "bpf_xdp_adjust_tail"),
    (109, "bpf_send_signal"),
    (117, "bpf_send_signal_thread"),
];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Section {
    pub name: String,
    /// The part of the section name before the first slash, which names the program type.
    pub kind: String,
    /// Whether the loader sends this section's programs to the kernel.
    pub loaded: bool,
    /// Loaded because a tail-call table names it, and never attached to anything.
    pub never_attached: bool,
    pub instructions: usize,
    /// Kernel helper IDs called, sorted and without repeats.
    pub helpers: Vec<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Violation {
    pub section: String,
    /// The forbidden helper, or `None` when the program type itself is the problem.
    pub helper: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Audit {
    pub object: String,
    pub sections: Vec<Section>,
    pub violations: Vec<Violation>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Name and bytes of every executable section of a 64-bit little-endian ELF object.
fn executable_sections(elf: &[u8]) -> Result<Vec<(String, &[u8])>, String> {
    if elf.get(..4) != Some(b"\x7fELF") || elf.get(4) != Some(&2) || elf.get(5) != Some(&1) {
        return Err("not a 64-bit little-endian ELF object".to_string());
    }
    let bad = || "truncated ELF section table".to_string();
    let table = u64_at(elf, 40).ok_or_else(bad)? as usize;
    let entry = usize::from(u16_at(elf, 58).ok_or_else(bad)?);
    let count = usize::from(u16_at(elf, 60).ok_or_else(bad)?);
    let names_index = usize::from(u16_at(elf, 62).ok_or_else(bad)?);
    let header = |i: usize| elf.get(table + i * entry..table + (i + 1) * entry).ok_or_else(bad);
    let range = |h: &[u8]| -> Result<&[u8], String> {
        let offset = u64_at(h, 24).ok_or_else(bad)? as usize;
        let size = u64_at(h, 32).ok_or_else(bad)? as usize;
        elf.get(offset..offset + size).ok_or_else(bad)
    };
    let names = range(header(names_index)?)?;
    let mut out = Vec::new();
    for i in 0..count {
        let h = header(i)?;
        const SHT_PROGBITS: u32 = 1;
        const SHF_EXECINSTR: u64 = 0x4;
        if u32_at(h, 4).ok_or_else(bad)? != SHT_PROGBITS || u64_at(h, 8).ok_or_else(bad)? & SHF_EXECINSTR == 0 {
            continue;
        }
        let start = u32_at(h, 0).ok_or_else(bad)? as usize;
        let tail = names.get(start..).ok_or_else(bad)?;
        let name = String::from_utf8_lossy(&tail[..tail.iter().position(|b| *b == 0).unwrap_or(tail.len())]).into_owned();
        out.push((name, range(h)?));
    }
    Ok(out)
}

/// Helper IDs called by a run of eBPF instructions.
fn helper_calls(code: &[u8]) -> Vec<i32> {
    const CALL: u8 = 0x85;
    const WIDE_LOAD: u8 = 0x18;
    let mut helpers = Vec::new();
    let mut i = 0;
    while i + 8 <= code.len() {
        let insn = &code[i..i + 8];
        // A source register of zero marks a helper call. One marks a call to a local function.
        if insn[0] == CALL && insn[1] >> 4 == 0 {
            helpers.push(i32::from_le_bytes([insn[4], insn[5], insn[6], insn[7]]));
        }
        // A 64-bit load occupies two slots, and the second is data.
        i += if insn[0] == WIDE_LOAD { 16 } else { 8 };
    }
    helpers.sort_unstable();
    helpers.dedup();
    helpers
}

/// Audits one object. `object` selects the load policy: OBI's object is loaded selectively,
/// and everything in our own objects is loaded.
pub fn audit_object(object: &str, elf: &[u8]) -> Result<Audit, String> {
    let selective = object == "obi_generic";
    let mut sections = Vec::new();
    let mut violations = Vec::new();
    for (name, code) in executable_sections(elf)? {
        // `.text` holds functions shared by programs. It is loaded as part of whichever program calls it.
        let shared_code = name == ".text";
        let kind = name.split('/').next().unwrap_or("").to_string();
        let loaded = shared_code || !selective || LOADABLE_SECTIONS.contains(&kind.as_str());
        let never_attached = selective && LOADED_NEVER_ATTACHED.contains(&kind.as_str());
        let helpers = helper_calls(code);
        if loaded {
            if !shared_code && !never_attached && !OBSERVING_TYPES.contains(&kind.as_str()) {
                violations.push(Violation {
                    section: name.clone(),
                    helper: None,
                    reason: format!("program type {kind:?} is not one that only observes"),
                });
            }
            for id in &helpers {
                if let Some((_, helper)) = FORBIDDEN_HELPERS.iter().find(|(forbidden, _)| forbidden == id) {
                    violations.push(Violation {
                        section: name.clone(),
                        helper: Some(helper.to_string()),
                        reason: format!("calls {helper}, which changes state outside the program"),
                    });
                }
            }
        }
        sections.push(Section { name, kind, loaded, never_attached, instructions: code.len() / 8, helpers });
    }
    Ok(Audit { object: object.to_string(), sections, violations })
}

/// Audits every object compiled into the agent.
pub fn audit_embedded() -> Vec<Audit> {
    infr_bpf::embedded_objects()
        .into_iter()
        .map(|(name, elf)| {
            audit_object(name, elf).unwrap_or_else(|e| Audit {
                object: name.to_string(),
                sections: Vec::new(),
                violations: vec![Violation { section: String::new(), helper: None, reason: format!("could not be read: {e}") }],
            })
        })
        .collect()
}
