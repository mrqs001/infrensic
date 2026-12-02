use infr_agent::audit::{Audit, audit_embedded, audit_object};

/// Builds a minimal 64-bit little-endian ELF with one executable section holding the given instructions.
fn elf_with_section(name: &str, insns: &[[u8; 8]]) -> Vec<u8> {
    let code: Vec<u8> = insns.iter().flatten().copied().collect();
    let strtab: Vec<u8> = [b"\0".as_slice(), name.as_bytes(), b"\0.shstrtab\0"].concat();
    let shstr_name = 1 + name.len() as u32 + 1;
    let code_off = 64u64;
    let str_off = code_off + code.len() as u64;
    let sh_off = str_off + strtab.len() as u64;
    let mut out = vec![0u8; 64];
    out[..4].copy_from_slice(b"\x7fELF");
    out[4] = 2; // 64-bit
    out[5] = 1; // little-endian
    out[6] = 1;
    out[16..18].copy_from_slice(&1u16.to_le_bytes()); // relocatable
    out[18..20].copy_from_slice(&247u16.to_le_bytes()); // EM_BPF
    out[40..48].copy_from_slice(&sh_off.to_le_bytes());
    out[58..60].copy_from_slice(&64u16.to_le_bytes()); // section header size
    out[60..62].copy_from_slice(&3u16.to_le_bytes()); // three sections
    out[62..64].copy_from_slice(&2u16.to_le_bytes()); // names live in section 2
    out.extend(&code);
    out.extend(&strtab);
    let header = |name: u32, kind: u32, flags: u64, offset: u64, size: u64| {
        let mut h = vec![0u8; 64];
        h[0..4].copy_from_slice(&name.to_le_bytes());
        h[4..8].copy_from_slice(&kind.to_le_bytes());
        h[8..16].copy_from_slice(&flags.to_le_bytes());
        h[24..32].copy_from_slice(&offset.to_le_bytes());
        h[32..40].copy_from_slice(&size.to_le_bytes());
        h
    };
    out.extend(header(0, 0, 0, 0, 0));
    out.extend(header(1, 1, 0x6, code_off, code.len() as u64)); // PROGBITS, ALLOC | EXECINSTR
    out.extend(header(shstr_name, 3, 0, str_off, strtab.len() as u64));
    out
}

fn call(helper: i32) -> [u8; 8] {
    let mut i = [0u8; 8];
    i[0] = 0x85;
    i[4..8].copy_from_slice(&helper.to_le_bytes());
    i
}
const EXIT: [u8; 8] = [0x95, 0, 0, 0, 0, 0, 0, 0];
const MOV_R0_0: [u8; 8] = [0xb7, 0, 0, 0, 0, 0, 0, 0];

fn audit(name: &str, insns: &[[u8; 8]]) -> Audit {
    audit_object("fixture", &elf_with_section(name, insns)).unwrap()
}

#[test]
fn own_objects_pass_the_audit() {
    let report = audit_embedded();
    for object in report.iter().filter(|o| o.object != "obi_generic") {
        assert!(object.violations.is_empty(), "{}: {:?}", object.object, object.violations);
        assert!(!object.sections.is_empty(), "{} has no program section", object.object);
        assert!(object.sections.iter().all(|s| s.loaded), "{}: every one of our own sections is loaded", object.object);
    }
    assert!(report.iter().any(|o| o.object == "edges"));
}

#[test]
fn a_program_calling_probe_write_user_is_a_violation() {
    let a = audit("kprobe/tcp_sendmsg", &[call(36), MOV_R0_0, EXIT]);
    assert_eq!(a.violations.len(), 1);
    assert_eq!(a.violations[0].helper.as_deref(), Some("bpf_probe_write_user"));
    assert_eq!(a.violations[0].section, "kprobe/tcp_sendmsg");
}

#[test]
fn override_return_send_signal_and_packet_rewrites_are_violations() {
    for (id, name) in [(58, "bpf_override_return"), (109, "bpf_send_signal"), (117, "bpf_send_signal_thread"), (9, "bpf_skb_store_bytes"), (23, "bpf_redirect")] {
        let a = audit("kprobe/x", &[call(id), EXIT]);
        assert_eq!(a.violations[0].helper.as_deref(), Some(name), "helper {id}");
    }
}

#[test]
fn reading_helpers_are_not_violations() {
    // probe_read_kernel, ktime_get_ns, ringbuf_reserve, ringbuf_submit, map_lookup_elem
    let a = audit("tracepoint/sock/inet_sock_set_state", &[call(113), call(5), call(131), call(132), call(1), EXIT]);
    assert!(a.violations.is_empty(), "{:?}", a.violations);
    assert_eq!(a.sections[0].helpers, vec![1, 5, 113, 131, 132]);
}

#[test]
fn a_tc_program_is_a_violation_by_its_type() {
    let a = audit("tc", &[MOV_R0_0, EXIT]);
    assert_eq!(a.violations.len(), 1);
    assert!(a.violations[0].helper.is_none());
    assert!(a.violations[0].reason.contains("program type"));
}

#[test]
fn a_call_to_a_local_function_is_not_a_helper_call() {
    // src_reg 1 marks a call to another function of the same object. Its immediate is an offset, not a helper.
    let mut local = call(36);
    local[1] = 0x10;
    let a = audit("kprobe/x", &[local, EXIT]);
    assert!(a.violations.is_empty());
    assert!(a.sections[0].helpers.is_empty());
}

#[test]
fn the_second_half_of_a_wide_load_is_not_read_as_an_instruction() {
    // ld_imm64 takes two slots. The second holds data that could look like "call 36".
    let wide = [0x18u8, 0, 0, 0, 0, 0, 0, 0];
    let a = audit("kprobe/x", &[wide, call(36), EXIT]);
    assert!(a.violations.is_empty(), "{:?}", a.violations);
}

#[test]
fn garbage_is_an_error_not_a_pass() {
    assert!(audit_object("x", b"not an elf file at all").is_err());
    assert!(audit_object("x", &[]).is_err());
}

#[test]
fn obi_object_is_audited_against_the_load_policy() {
    let report = audit_embedded();
    let obi = report.iter().find(|o| o.object == "obi_generic").unwrap();
    // Sections the loader keeps out of the kernel are listed and cannot be violations.
    assert!(obi.sections.iter().any(|s| s.name.starts_with("uprobe") && !s.loaded));
    assert!(obi.sections.iter().any(|s| s.name == "iter/tcp" && !s.loaded));
    // Socket programs are loaded and marked as never attached.
    assert!(obi.sections.iter().filter(|s| s.name.starts_with("socket")).all(|s| s.loaded && s.never_attached));
    assert!(obi.violations.iter().all(|v| obi.sections.iter().any(|s| s.name == v.section && s.loaded)));
}

#[test]
fn a_raw_tracepoint_observes_and_its_writable_variant_does_not() {
    let a = audit("raw_tp/inet_sock_set_state", &[call(113), call(131), call(132), EXIT]);
    assert!(a.violations.is_empty(), "{:?}", a.violations);
    // A writable raw tracepoint may change the buffer the kernel handed it.
    let w = audit("raw_tp.w/nbd_send_request", &[MOV_R0_0, EXIT]);
    assert_eq!(w.violations.len(), 1);
    assert!(w.violations[0].reason.contains("program type"));
}
