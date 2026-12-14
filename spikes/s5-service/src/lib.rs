pub mod index;
pub mod installation;
pub mod journal;
pub mod memory;
mod mft;
pub mod pending;
pub mod pipe;
pub mod private_dir;
pub mod privilege;
pub mod scm;
mod search;
mod snapshot;
pub mod win;

pub const SERVICE: &str = "mdfile-s5-spike";
pub const PIPE: &str = r"\\.\pipe\mdfile-s5-spike-v1";
