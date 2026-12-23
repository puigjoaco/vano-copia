//! Adaptadores del ejecutable Linux.
pub mod clipboard;
mod display;
pub use display::HardwareError;
pub mod input;
pub mod kwin;
pub mod portal;
pub mod sample;
pub mod seat;
pub mod window;
pub mod workspace;
