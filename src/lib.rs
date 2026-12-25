//! CoordinationHub: live coordination and work ownership for coding agents.

pub mod act_board;
pub mod act_identity;
pub mod act_lock;
pub mod act_seal;
pub mod act_view;
pub mod argparse;
pub mod cli;
pub mod cli_catalog;
pub mod cli_cmds;
pub mod cli_text;
pub mod db;
pub mod engine;
pub mod gate;
pub mod git_exec;
pub mod groups;
pub mod hooks;
pub mod house;
pub mod http;
pub mod json;
pub mod mcp;
pub mod names;
pub mod rand;
pub mod ratchet;
pub mod ready;
pub mod root_guard;
pub mod scope_expansion;
pub mod seam_waves;
pub mod util;
pub mod validate;
pub mod velum;
pub mod waits;
pub mod wave_barrier;
pub mod wave_cli;
pub mod wave_gov_cli;
pub mod wave_state;

pub use engine::Engine;
pub use json::Value;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
