use infr_bpf::obi::types::http_info;
use infr_bpf::obi::{EVENT_K_HTTP_REQUEST, HTTP_TYPE_CLIENT, HTTP_TYPE_SERVER};
use infr_model::Role;

use super::{DecodeError, Decoded, endpoints, read_event};

/// Splits `METHOD SP TARGET SP ...` and rejects anything that is not a plausible request line.
fn request_line(buf: &[u8]) -> Result<(String, String), DecodeError> {
    let end = buf.iter().position(|b| *b == 0 || *b == b'\r' || *b == b'\n').unwrap_or(buf.len());
    let mut parts = buf[..end].split(|b| *b == b' ');
    let method = parts.next().unwrap_or(&[]);
    let target = parts.next().ok_or(DecodeError::Malformed("no request target"))?;
    if method.is_empty() || method.len() > 16 || !method.iter().all(u8::is_ascii_uppercase) {
        return Err(DecodeError::Malformed("not an HTTP method"));
    }
    if target.is_empty() || !target.iter().all(|b| b.is_ascii_graphic()) {
        return Err(DecodeError::Malformed("not a request target"));
    }
    Ok((String::from_utf8_lossy(method).into_owned(), String::from_utf8_lossy(target).into_owned()))
}

/// Decodes a kernel-captured HTTP/1 request event.
pub fn decode_http1(raw: &[u8]) -> Result<Decoded, DecodeError> {
    let event: http_info = read_event(raw, EVENT_K_HTTP_REQUEST)?;
    let role = match event.r#type {
        HTTP_TYPE_SERVER => Role::Server,
        HTTP_TYPE_CLIENT => Role::Client,
        _ => return Err(DecodeError::Malformed("neither a served nor a made request")),
    };
    let (method, target) = request_line(&event.buf)?;
    let (local, remote) = endpoints(&event.conn_info, role);
    Ok(Decoded {
        pid: event.pid.host_pid,
        role,
        local,
        remote,
        method,
        target,
        status: event.status,
        start_mono_ns: event.start_monotime_ns,
        duration_ns: event.end_monotime_ns.saturating_sub(event.start_monotime_ns),
    })
}
