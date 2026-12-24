// SPDX-License-Identifier: Apache-2.0
//! Durations as the commands take them: a whole number and one unit, such as `30s`, `15m`, `2h` or `7d`.

/// The seconds `text` names.
pub(crate) fn seconds(text: &str) -> Result<u64, String> {
    let bad = || format!("`{text}` is not a duration; write one such as 30s, 15m, 2h or 7d");
    let at = text.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
    let (number, unit) = text.split_at(at);
    let unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(bad()),
    };
    let number: u64 = number.parse().map_err(|_| bad())?;
    number.checked_mul(unit).ok_or_else(bad)
}

/// `seconds` in the largest unit that divides it.
pub(crate) fn short(seconds: u64) -> String {
    for (unit, name) in [(86400, "d"), (3600, "h"), (60, "m")] {
        if seconds > 0 && seconds.is_multiple_of(unit) {
            return format!("{}{name}", seconds / unit);
        }
    }
    format!("{seconds}s")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_number_and_one_unit() {
        for (text, want) in [
            ("0s", 0),
            ("30s", 30),
            ("15m", 900),
            ("2h", 7200),
            ("7d", 604_800),
        ] {
            assert_eq!(seconds(text), Ok(want), "{text}");
            assert_eq!(short(want), text);
        }
        assert_eq!(short(90), "90s");
        for text in [
            "",
            "15",
            "m",
            "-5m",
            "1h30m",
            "5 m",
            "5M",
            "99999999999999999999s",
            "999999999999999999d",
        ] {
            assert!(seconds(text).is_err(), "{text}");
        }
    }
}
