use serde_json::Value;

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Parses ISO 8601 (`2015-01-25T08:00:00Z`, optional fraction and offset)
/// into epoch seconds.
pub fn parse_iso8601(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let slice = b.get(r)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse::<i64>().ok()
    };
    let (y, mo, d, h, mi, se) = (
        digits(0..4)?,
        digits(5..7)?,
        digits(8..10)?,
        digits(11..13)?,
        digits(14..16)?,
        digits(17..19)?,
    );
    let mut rest = s.get(19..)?;
    let mut frac = 0.0;
    if let Some(r) = rest.strip_prefix('.') {
        let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
        if end == 0 {
            return None;
        }
        frac = format!("0.{}", &r[..end]).parse().ok()?;
        rest = &r[end..];
    }
    let offset = match rest.as_bytes() {
        b"" | b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
            if h1.is_ascii_digit()
                && h2.is_ascii_digit()
                && m1.is_ascii_digit()
                && m2.is_ascii_digit() =>
        {
            let hh = ((*h1 - b'0') as i64) * 10 + (*h2 - b'0') as i64;
            let mm = ((*m1 - b'0') as i64) * 10 + (*m2 - b'0') as i64;
            let dir = if *sign == b'-' { -1 } else { 1 };
            dir * (hh * 3600 + mm * 60)
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se - offset;
    Some(secs as f64 + frac)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

/// Parses an RFC 7231 IMF-fixdate (`Sun, 25 Jan 2015 08:00:00 GMT`).
pub fn parse_http_date(s: &str) -> Option<f64> {
    let s = s.split_once(", ").map_or(s, |(_, r)| r);
    let mut it = s.split_whitespace();
    let d: i64 = it.next()?.parse().ok()?;
    let month = it.next()?;
    let mo = MONTHS
        .iter()
        .position(|m| *m == month)
        .map(|i| i as i64 + 1)?;
    let y: i64 = it.next()?.parse().ok()?;
    let t = it.next()?;
    let (hms, frac) = t.split_once('.').map_or((t, None), |(a, b)| (a, Some(b)));
    let mut hp = hms.split(':').map(|x| x.parse::<i64>().ok());
    let (h, mi, se) = (hp.next()??, hp.next()??, hp.next()??);
    let frac = frac.map_or(Some(0.0), |f| format!("0.{f}").parse().ok())?;
    Some((days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se) as f64 + frac)
}

fn split(epoch: f64) -> (i64, i64, i64, i64, i64, i64, i64, usize) {
    let total_ms = if epoch.is_finite() {
        (epoch * 1000.0)
            .round()
            .clamp(i64::MIN as f64, i64::MAX as f64) as i128
    } else {
        0
    };
    let secs = total_ms.div_euclid(1000) as i64;
    let ms = total_ms.rem_euclid(1000) as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let wd = days.rem_euclid(7) as usize;
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60, ms, wd)
}

fn fraction(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let s = format!("{ms:03}");
    format!(".{}", s.trim_end_matches('0'))
}

pub fn format_iso8601(epoch: f64) -> String {
    let (y, m, d, h, mi, s, ms, _) = split(epoch);
    format!(
        "{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}{}Z",
        fraction(ms)
    )
}

pub fn format_http_date(epoch: f64) -> String {
    let (y, m, d, h, mi, s, ms, wd_idx) = split(epoch);
    let wd = WEEKDAYS[wd_idx];
    format!(
        "{wd}, {d:02} {} {y:04} {h:02}:{mi:02}:{s:02}{} GMT",
        MONTHS[m as usize - 1],
        fraction(ms)
    )
}

pub fn format_epoch(epoch: f64) -> String {
    if epoch.fract() == 0.0 {
        format!("{}", epoch as i64)
    } else {
        format!("{epoch}")
    }
}

pub fn parse_any(s: &str, format: &str) -> Option<f64> {
    match format {
        "unixTimestamp" => s.parse().ok(),
        "rfc822" => parse_http_date(s),
        _ => parse_iso8601(s).or_else(|| s.parse().ok()),
    }
}

pub fn epoch_value(epoch: f64) -> Value {
    if epoch.fract() == 0.0 {
        Value::from(epoch as i64)
    } else {
        Value::from(epoch)
    }
}

pub fn value_epoch(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => parse_iso8601(s).or_else(|| s.parse().ok()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips() {
        assert_eq!(parse_iso8601("2015-01-25T08:00:00Z"), Some(1422172800.0));
        assert_eq!(format_iso8601(1422172800.0), "2015-01-25T08:00:00Z");
        assert_eq!(format_iso8601(1422172800.123), "2015-01-25T08:00:00.123Z");
        assert_eq!(
            format_http_date(1422172800.0),
            "Sun, 25 Jan 2015 08:00:00 GMT"
        );
        assert_eq!(
            parse_http_date("Sun, 25 Jan 2015 08:00:00 GMT"),
            Some(1422172800.0)
        );
        assert_eq!(
            parse_iso8601("2019-12-16T23:48:18+01:00"),
            Some(1576536498.0)
        );
        assert_eq!(parse_iso8601("2015-01-25T08:00:00é1234"), None);
        assert_eq!(format_iso8601(1_700_000_000.000_4), "2023-11-14T22:13:20Z");
        assert_eq!(format_iso8601(1_700_000_000.999_6), "2023-11-14T22:13:21Z");
        assert_eq!(format_iso8601(-0.000_4), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso8601(-0.999_6), "1969-12-31T23:59:59Z");
        assert!(format_iso8601(1_700_000_000.000_4) < format_iso8601(1_700_000_000.999_6));
        assert!(!format_http_date(1_700_000_000.000_4).contains(". GMT"));
        assert!(!format_http_date(1_700_000_000.999_6).contains(". GMT"));
    }
}
