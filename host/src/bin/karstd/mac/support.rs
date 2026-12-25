//! Karst Support, help for one time, exists for Windows only so far.

use anyhow::{bail, Result};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

pub static ON: AtomicBool = AtomicBool::new(false);
pub static HELPER: Mutex<Option<String>> = Mutex::new(None);

pub fn run() -> Result<()> {
    bail!("Karst Support is not made for the Mac yet")
}
