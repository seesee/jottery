//! What every kind of change stores. `pinned` is a device that hasn't joined a sealed
//! account, whose rows must stay what they always were. `joined` is one that has.

mod guard;
mod joined;
mod leaving;
mod pinned;
mod replaced;
pub mod vault;
