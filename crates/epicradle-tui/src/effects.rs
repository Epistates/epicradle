//! Idle-safe RGB color transitions and pulse animation helpers (**0% idle CPU**).

use ratatui::style::Color;

const TRANSITION_FRAMES: u8 = 6;

/// Tracks transient UI highlight decays without waking the event loop when idle.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TransitionState {
    remaining_frames: u8,
}

impl TransitionState {
    /// Triggers a short smooth highlight decay (`~240ms` across 6 frames at `40ms`).
    pub const fn trigger(&mut self) {
        self.remaining_frames = TRANSITION_FRAMES;
    }

    /// Advances one animation frame and clears automatically upon reaching `0`.
    pub const fn step(&mut self) {
        self.remaining_frames = self.remaining_frames.saturating_sub(1);
    }

    /// Returns `true` only while a transition is actively decaying.
    pub const fn is_active(self) -> bool {
        self.remaining_frames > 0
    }

    /// Normalized intensity in `[0.0, 1.0]` for interpolating border/header accents.
    pub fn intensity(self) -> f32 {
        f32::from(self.remaining_frames) / f32::from(TRANSITION_FRAMES)
    }
}

/// Linearly interpolates between two RGB [`Color`]s (`t` clamped to `[0.0, 1.0]`).
pub fn lerp_color(from: Color, to: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (from, to) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| -> u8 {
                let af = f32::from(a);
                let bf = f32::from(b);
                (af + (bf - af) * t).round().clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => {
            if t >= 0.5 {
                to
            } else {
                from
            }
        }
    }
}
