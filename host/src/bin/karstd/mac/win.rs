//! Window mode is not built for the Mac yet.

pub const AVAILABLE: bool = false;

pub struct Window {
    pub id: isize,
    pub title: String,
    pub app: String,
}

pub fn list() -> Vec<Window> {
    Vec::new()
}

pub fn area() -> Option<(i32, i32, i32, i32)> {
    None
}

pub fn shown() -> Option<isize> {
    None
}

pub fn show(_id: isize, _wide: i32, _high: i32) -> bool {
    false
}

pub fn restore() {}
