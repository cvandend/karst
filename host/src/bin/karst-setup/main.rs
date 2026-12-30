//! karst-setup: the installer for Windows (see imp.rs). One file that carries the programs.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod imp;

fn main() {
    #[cfg(windows)]
    imp::main();
}
