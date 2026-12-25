//! The Mac's screen settings. Changing the resolution and hiding the wallpaper are not built
//! for the Mac yet, so the phone is offered neither.

pub fn resolutions() -> (Vec<(u32, u32)>, (u32, u32)) {
    let (w, h) = crate::input::whole_screen();
    (Vec::new(), (w as u32, h as u32))
}

pub fn set_resolution(_width: u32, _height: u32) -> bool {
    false
}

pub fn restore() {}

pub fn wallpaper(_hide: bool) {}

pub fn apply_wallpaper(_hide: bool) {}
