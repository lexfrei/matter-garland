//! The light behind the Matter clusters, without the hardware.

mod light;
mod sync;

pub use light::{Light, State};
pub use sync::{ColorCommands, LevelCommands, Reports};
