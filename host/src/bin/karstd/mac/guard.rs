//! Keeping the person at the computer out during a session: not built for the Mac yet.

pub fn can_sas() -> bool {
    false
}

pub fn sas() {}

pub fn set_block(_on: bool) {}

pub fn blocked() -> bool {
    false
}

pub fn set_dark(_on: bool) {}

pub fn darkened() -> bool {
    false
}

pub fn release() {}
