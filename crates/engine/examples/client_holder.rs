//! Test helper, not part of the product: a client process that starts the engine, prints `worker <pid>` once the
//! worker is ready and then just lives until it is killed (test `client_death_terminates_the_worker`).
//!
//! client_holder <writepilot-engine.exe> <llama dir> <model>

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use writepilot_core::catalog::PromptFormat;
use writepilot_core::select::Accelerator;
use writepilot_core::supervisor::{EngineState, Event};
use writepilot_engine::client::{Client, ClientConfig, Launch};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let launch = Launch { accelerator: Accelerator::Cpu, lib: PathBuf::from(&a[2]), cudart: None, device: "cpu".into(), vram: None };
    let mut cfg = ClientConfig::new(PathBuf::from(&a[1]), PathBuf::from(&a[3]), PromptFormat::Raw, vec![launch]);
    cfg.threads = 2;
    cfg.ctx = 512;
    cfg.batch = 128;
    let client = Client::start(cfg).expect("client starts");
    loop {
        match client.events().recv_timeout(Duration::from_secs(120)) {
            Ok(Event::State(EngineState::Ready { pid, .. })) => {
                println!("worker {pid}");
                let _ = std::io::stdout().flush();
                break;
            }
            Ok(Event::State(EngineState::Stopped { reason })) => panic!("engine stopped: {reason}"),
            Ok(_) => {}
            Err(e) => panic!("no ready: {e}"),
        }
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}
