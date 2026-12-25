//! karst-tray: the Karst icon next to the clock, on Windows (see imp.rs).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod imp;

fn main() {
    #[cfg(windows)]
    imp::main();
}
