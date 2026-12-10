//! File search on Windows: where to look, the resident engine, icons and opening; and Full Drive (the app's `hub` and
//! `client`, the elevated `helper`, the `pipe` between them and the `volume` calls).

pub mod client;
pub mod engine;
pub mod helper;
pub mod hub;
pub mod icons;
pub mod open;
mod pipe;
pub mod roots;
mod volume;
mod watch;
