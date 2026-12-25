//! On a Mac karstd is started by launchd in the session of the person who is signed in
//! (see `karst agent install`); there is no service of its own as on Windows.

use anyhow::{bail, Result};

pub fn die_together() {}

pub fn on_desktop(_args: &[String]) -> ! {
    std::process::exit(1)
}

pub fn run() -> Result<()> {
    bail!("on a Mac, use: karst agent install")
}
