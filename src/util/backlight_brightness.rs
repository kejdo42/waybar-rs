// backlight_brightness.hpp — scroll brightness computation shared by backlight.

use std::f64;

/// Compute-and-write `scroll_brightness`.
pub fn scroll_brightness<W>(
    current: i32,
    maximum: i32,
    increase: bool,
    step: f64,
    minimum: f64,
    mut write: W,
) where
    W: FnMut(i32),
{
    if maximum <= 0 || !step.is_finite() || step <= 0.0 || !minimum.is_finite() {
        return;
    }

    let current = current.clamp(0, maximum);
    let step = step.min(100.0);
    let mut delta = ((step * f64::from(maximum) / 100.0) as i32).max(1);
    // Compare in percent to avoid moving a rounding boundary through conversion.
    if (f64::from(delta) + 0.5) * 100.0 / f64::from(maximum) <= step {
        delta += 1;
    }

    if increase {
        // Equality with the cache does not imply equality with the hardware.
        write(current + delta.min(maximum - current));
        return;
    }

    let minimum = minimum.clamp(0.0, 100.0);
    let mut lower = (minimum * f64::from(maximum) / 100.0) as i32;
    if f64::from(lower) * 100.0 / f64::from(maximum) < minimum {
        lower += 1;
    }
    if current > lower {
        write(current - delta.min(current - lower));
    }
}
