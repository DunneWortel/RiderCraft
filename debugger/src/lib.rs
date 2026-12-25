//! A debugger for .NET programs. It drives the runtime's own debugging
//! interface and speaks the Debug Adapter Protocol on its pipes.

mod body;
mod callback;
mod com;
mod dap;
mod edits;
mod engine;
mod eval;
mod heap;
mod il;
mod memory;
mod metadata;
mod model;
mod names;
mod nearby;
mod number;
pub mod outline;
mod pdb;
pub mod pty;
mod reload;
mod runs;
mod scene;
mod shim;
mod show;
mod step;
mod tasks;
mod units;
mod values;
mod waiters;

pub use memory::{decode, encode};
pub use nearby::names;
pub use pdb::source;
use serde_json::Value;

/// Everything the engine waits for comes through one queue.
enum Message {
    Request(Value),
    /// The other side is gone.
    Closed,
    /// The runtime of the program is there.
    Attached(com::Result<(com::CorDebug, com::Process)>),
    Callback(callback::Callback),
    Output(&'static str, String),
}

/// Where the library is that finds a program's runtime.
pub const SHIM: &str = "RIDERCRAFT_DBGSHIM";

/// Serves one debugging session on this process's input and output.
pub fn serve() {
    #[cfg(windows)]
    if let Err(error) = shim::quiet_console() {
        log::warn!("{error:#}");
    }
    dap::serve();
}

/// Whether this can be a breakpoint's hit count: `5`, `>= 5`, `% 5`.
pub fn is_hit_count(text: &str) -> bool {
    engine::HitRule::parse(text).is_ok()
}
