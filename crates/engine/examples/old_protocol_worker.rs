//! Test helper, not part of the product: a worker of another protocol version. It greets the client with
//! `PROTOCOL_VERSION + 1` and then only waits for its channel to close, as an old worker left running after an update
//! would look to a new client (test `protocol_version_mismatch_is_refused`).

use std::io::{Read, Write};

use writepilot_core::protocol::{PROTOCOL_VERSION, WorkerMsg, encode};
use writepilot_engine::process::inherited_pipe;

fn arg(name: &str) -> String {
    let args: Vec<String> = std::env::args().collect();
    let i = args.iter().position(|a| a == name).unwrap_or_else(|| panic!("{name} missing"));
    args[i + 1].clone()
}

fn main() {
    let mut input = inherited_pipe(&arg("--pipe-in")).expect("inherited input pipe");
    let mut output = inherited_pipe(&arg("--pipe-out")).expect("inherited output pipe");
    let hello = encode(&WorkerMsg::Hello { version: PROTOCOL_VERSION + 1, pid: std::process::id() });
    output.write_all(format!("{hello}\n").as_bytes()).expect("write hello");
    let mut sink = Vec::new();
    let _ = input.read_to_end(&mut sink);
}
