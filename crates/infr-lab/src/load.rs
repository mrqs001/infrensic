//! Known loads for the metrics gate, from the one static binary that runs in a unit, a
//! container and a pod alike: a CPU kept busy a set share of the time, memory kept resident, a
//! child killed for going over its limit under a supervisor that lives on, and bytes sent over
//! a socket.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// Keeps one CPU busy for `share` of each 20 ms, for ever.
pub fn burn(share: f64) -> ! {
    let period = Duration::from_millis(20);
    let busy = period.mul_f64(share.clamp(0.0, 1.0));
    loop {
        let start = Instant::now();
        while start.elapsed() < busy {
            std::hint::spin_loop();
        }
        if let Some(rest) = period.checked_sub(start.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

/// Allocates `mib` MiB, writes every page so it is resident, and keeps writing it every few
/// seconds so it stays so.
pub fn hold(mib: usize) -> ! {
    let mut block = vec![0u8; mib << 20];
    let mut round = 1u8;
    loop {
        for page in block.chunks_mut(4096) {
            page[0] = round;
        }
        round = round.wrapping_add(1);
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// After `after`, starts a child that holds `mib` MiB, waits for it, says how it ended, and
/// lives on: a container whose child is killed for memory, and that is not itself gone.
pub fn oom(mib: usize, after: Duration) -> ! {
    std::thread::sleep(after);
    let me = std::env::current_exe().expect("the binary's own path");
    match std::process::Command::new(me).args(["load", "hold", "--mib", &mib.to_string()]).spawn() {
        Ok(mut child) => {
            println!("child {} started", child.id());
            match child.wait() {
                Ok(status) => println!("child {} ended: {status}", child.id()),
                Err(e) => println!("child {} could not be waited for: {e}", child.id()),
            }
        }
        Err(e) => println!("the child did not start: {e}"),
    }
    let _ = std::io::stdout().flush();
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Takes connections and reads everything sent, for ever.
pub fn sink(listen: &str) -> ! {
    let listener = TcpListener::bind(listen).expect("the address to listen on");
    let mut buffer = vec![0u8; 1 << 16];
    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        while matches!(stream.read(&mut buffer), Ok(n) if n > 0) {}
    }
    unreachable!("a listener's connections do not end")
}

/// Sends `mib` MiB to `to` and returns.
pub fn blast(to: &str, mib: usize) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(to)?;
    let chunk = vec![0x5au8; 1 << 20];
    for _ in 0..mib {
        stream.write_all(&chunk)?;
    }
    stream.flush()
}
