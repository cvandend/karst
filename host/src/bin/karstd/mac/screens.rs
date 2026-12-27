//! The screens of this computer. On the Mac a session shows the main screen; the choice of
//! screen and a virtual screen are not made yet.

use serde_json::Value;

pub fn json() -> Vec<Value> {
    Vec::new()
}

pub fn shown() -> u32 {
    0
}

pub fn choose(_id: u32) -> bool {
    false
}

pub fn session(_on: bool) {}

pub fn keep() {}

pub fn tidy_later(_seconds: u64) {}
