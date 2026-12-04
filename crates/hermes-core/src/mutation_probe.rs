//! Probe.

/// Clamp a percentage to 100.
pub fn clamp_percent(value: u32) -> u32 {
    if value > 100 {
        100
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::clamp_percent;

    #[test]
    fn clamps_above_100_only() {
        assert_eq!(clamp_percent(150), 100);
        assert_eq!(clamp_percent(40), 40);
    }
}
