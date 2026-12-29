//! The optional status line.

use pengvin_mod::overlay::Overlay;

pub fn status_line(on: bool, pack: &str, muted: u64, voices: usize) -> String {
    let state = if on { "ON" } else { "OFF" };
    format!("BGS: {state} | Pack: {pack} | Muted: {muted} | Voices: {voices}")
}

/// Bottom-left pill.
pub fn draw_status(surface: &Overlay, text: &str) {
    let ui = (surface.height / 1080.0).max(0.5);
    let scale = 0.8 * ui;
    let (tw, th) = surface.measure(text, scale);
    let (w, h) = (tw + 20.0 * ui, th + 10.0 * ui);
    let (x, y) = (16.0 * ui, surface.height - h - 16.0 * ui);
    surface.rect(x, y, w, h, [0.05, 0.06, 0.08, 0.6], h * 0.5);
    surface.text(
        x + 10.0 * ui,
        y + 5.0 * ui,
        text,
        scale,
        [0.96, 0.97, 0.98, 0.9],
        0,
    );
}
