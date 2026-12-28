//! The light behind the Matter clusters, without the hardware.

mod light;
mod power;
mod sync;

pub use light::{Light, State};
pub use power::limit_current;
pub use sync::{ColorCommands, LevelCommands, Reports};
