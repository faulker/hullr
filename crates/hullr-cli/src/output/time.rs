//! Times on the command line: RFC 3339, unix seconds and relative durations.

use anyhow::{bail, Result};

/// Days since 1970-01-01 of a civil date (Howard Hinnant).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// RFC3339 UTC timestamp from unix millis, without a date crate.
pub fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let z = secs.div_euclid(86400) + 719468;
    let rem = secs.rem_euclid(86400);
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem % 3600 / 60, rem % 60, ms.rem_euclid(1000))
}

/// `2026-01-31[T10:00[:00[.5]][Z|+02:00]]` as unix millis; UTC without a zone.
fn date(s: &str) -> Option<i64> {
    let (day, rest) = s.split_once(['T', ' ']).unwrap_or((s, ""));
    let mut p = day.splitn(3, '-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (p.next()??, p.next()??, p.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (clock, offset) = match rest.find(['Z', '+', '-']) {
        Some(i) if &rest[i..] == "Z" => (&rest[..i], 0),
        Some(i) => {
            let (h, m) = rest[i + 1..].split_once(':')?;
            let mins = h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?;
            (&rest[..i], if rest[i..].starts_with('-') { -mins } else { mins })
        }
        None => (rest, 0),
    };
    let mut ms = 0f64;
    if !clock.is_empty() {
        let parts: Vec<&str> = clock.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        for (part, unit) in parts.iter().zip([3_600_000.0, 60_000.0, 1000.0]) {
            ms += part.parse::<f64>().ok()? * unit;
        }
    }
    Some(days(y, m, d) * 86_400_000 + ms.round() as i64 - offset * 60_000)
}

/// Parse a `--since`/`--until` value into unix millis.
pub fn parse(s: &str) -> Result<i64> {
    if let Ok(secs) = s.parse::<f64>() {
        return Ok((secs * 1000.0) as i64);
    }
    if let Some(ms) = date(s) {
        return Ok(ms);
    }
    match hullr_compose::units::duration_secs_ceil(s) {
        Ok(secs) => Ok((hullr_core::now_unix() - secs as i64) * 1000),
        Err(_) => bail!("bad time '{s}' (want 2026-01-31T10:00:00Z, unix seconds or a duration like 10m)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        for ms in [0, 1_700_000_000_123, 951_782_400_000] {
            assert_eq!(parse(&rfc3339(ms)).unwrap(), ms);
        }
        assert_eq!(parse("2023-11-14").unwrap(), 1_699_920_000_000);
        assert_eq!(parse("2023-11-15T00:13:20+02:00").unwrap(), 1_700_000_000_000);
        assert_eq!(parse("1700000000").unwrap(), 1_700_000_000_000);
        let ago = hullr_core::now_unix() * 1000 - parse("10m").unwrap();
        assert!((600_000..=602_000).contains(&ago));
        assert!(parse("yesterday").is_err() && parse("2023-13-01").is_err());
    }
}
