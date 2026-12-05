//! WritePilot engine on Windows: llama.cpp b12110 release DLLs through own bindings
//! ([`ffi`]), the model with two contexts ([`model`]), the worker process ([`worker`], started as
//! `writepilot-engine worker`), its Windows plumbing ([`process`]) and the client with supervision ([`client`]);
//! detection of the machine ([`hardware`]), bundle and speed probes ([`probe`]) and the choice on the machine ([`setup`]).
//! Everything that can be checked without Windows lives in `writepilot-core`.

pub mod client;
pub mod ffi;
pub mod hardware;
pub mod model;
pub mod probe;
pub mod process;
pub mod setup;
pub mod worker;
