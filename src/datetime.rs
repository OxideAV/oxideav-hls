//! The date/time form `EXT-X-PROGRAM-DATE-TIME` and `EXT-X-DATERANGE`
//! use (RFC 8216 §4.3.2.6): `YYYY-MM-DDThh:mm:ss.SSSZ`, with the
//! fraction and the time zone optional.

use std::fmt;
use std::time::Duration;

/// An instant: milliseconds on the UTC time line, and the zone it was
/// written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DateTime {
    unix_millis: i64,
    offset_minutes: Option<i16>,
}

/// Days from 1970-01-01 to `y-m-d` in the proleptic Gregorian calendar.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

fn digits(s: &[u8]) -> Option<i64> {
    if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(s.iter().fold(0i64, |v, b| v * 10 + i64::from(b - b'0')))
}

impl DateTime {
    /// An instant from milliseconds since 1970-01-01T00:00:00Z and the
    /// offset from UTC (minutes east) to write it with; `None` writes
    /// no zone.
    pub fn from_unix_millis(unix_millis: i64, offset_minutes: Option<i16>) -> Self {
        Self {
            unix_millis,
            offset_minutes,
        }
    }

    /// Parse `YYYY-MM-DDThh:mm[:ss[.fff…]][Z|±hh[:mm]|±hhmm]`. A value
    /// without a zone is read as UTC (§6.3.3 lets a client assume local
    /// time; this crate does not know the local zone). Fractions beyond
    /// the millisecond are dropped.
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() < 16 || b.len() > 40 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' {
            return None;
        }
        if !matches!(b[10], b'T' | b't' | b' ') {
            return None;
        }
        let year = digits(&b[0..4])?;
        let month = digits(&b[5..7])?;
        let day = digits(&b[8..10])?;
        let hour = digits(&b[11..13])?;
        let minute = digits(&b[14..16])?;
        let mut i = 16;
        let mut second = 0;
        let mut millis = 0;
        if b.get(i) == Some(&b':') {
            // A leap second is read as the last second of its minute.
            second = digits(b.get(i + 1..i + 3)?)?;
            if second == 60 {
                second = 59;
            }
            i += 3;
            if matches!(b.get(i), Some(b'.' | b',')) {
                i += 1;
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                let mut scale = 100;
                for d in &b[start..i.min(start + 3)] {
                    millis += i64::from(d - b'0') * scale;
                    scale /= 10;
                }
            }
        }
        let offset_minutes = match b.get(i) {
            None => None,
            Some(b'Z' | b'z') if i + 1 == b.len() => Some(0i16),
            Some(sign @ (b'+' | b'-')) => {
                let rest = &b[i + 1..];
                let (hh, mm) = match rest.len() {
                    2 => (digits(rest)?, 0),
                    4 => (digits(&rest[..2])?, digits(&rest[2..])?),
                    5 if rest[2] == b':' => (digits(&rest[..2])?, digits(&rest[3..])?),
                    _ => return None,
                };
                if hh > 23 || mm > 59 {
                    return None;
                }
                let total = (hh * 60 + mm) as i16;
                Some(if *sign == b'-' { -total } else { total })
            }
            Some(_) => return None,
        };
        if !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return None;
        }
        let days = days_from_civil(year, month, day);
        let local = ((days * 24 + hour) * 60 + minute) * 60 + second;
        let utc = local - i64::from(offset_minutes.unwrap_or(0)) * 60;
        Some(Self {
            unix_millis: utc * 1000 + millis,
            offset_minutes,
        })
    }

    /// Milliseconds since 1970-01-01T00:00:00Z.
    pub fn unix_millis(&self) -> i64 {
        self.unix_millis
    }

    /// The zone the value was written in, as minutes east of UTC;
    /// `None` when it named none.
    pub fn offset_minutes(&self) -> Option<i16> {
        self.offset_minutes
    }

    /// This instant moved forward by `d` (to the millisecond), in the
    /// same zone.
    pub fn plus(&self, d: Duration) -> Self {
        Self {
            unix_millis: self
                .unix_millis
                .saturating_add(i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
            offset_minutes: self.offset_minutes,
        }
    }

    /// This instant moved back by `d` (to the millisecond), in the
    /// same zone.
    pub fn minus(&self, d: Duration) -> Self {
        Self {
            unix_millis: self
                .unix_millis
                .saturating_sub(i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
            offset_minutes: self.offset_minutes,
        }
    }
}

impl fmt::Display for DateTime {
    /// `YYYY-MM-DDThh:mm:ss.SSS` and the zone it was parsed with.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let offset = i64::from(self.offset_minutes.unwrap_or(0));
        let local = self.unix_millis.saturating_add(offset * 60_000);
        let millis = local.rem_euclid(1000);
        let secs = local.div_euclid(1000);
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        let tod = secs.rem_euclid(86_400);
        write!(
            f,
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}",
            tod / 3600,
            tod / 60 % 60,
            tod % 60
        )?;
        match self.offset_minutes {
            None => Ok(()),
            Some(0) => f.write_str("Z"),
            Some(o) => {
                let sign = if o < 0 { '-' } else { '+' };
                let o = o.unsigned_abs();
                write!(f, "{sign}{:02}:{:02}", o / 60, o % 60)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_example() {
        // RFC 8216 §4.3.2.6.
        let t = DateTime::parse("2010-02-19T14:54:23.031+08:00").unwrap();
        assert_eq!(t.offset_minutes(), Some(480));
        // 2010-02-19T06:54:23.031Z
        assert_eq!(t.unix_millis(), 1_266_562_463_031);
        assert_eq!(t.to_string(), "2010-02-19T14:54:23.031+08:00");
    }

    #[test]
    fn forms() {
        let z = DateTime::parse("1970-01-01T00:00:00Z").unwrap();
        assert_eq!(z.unix_millis(), 0);
        assert_eq!(z.to_string(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            DateTime::parse("1970-01-01T00:00:01.5")
                .unwrap()
                .unix_millis(),
            1500
        );
        assert_eq!(
            DateTime::parse("1970-01-01T01:00:00-0130")
                .unwrap()
                .unix_millis(),
            9_000_000
        );
        assert_eq!(
            DateTime::parse("2000-02-29T23:59:59.999999+00")
                .unwrap()
                .to_string(),
            "2000-02-29T23:59:59.999Z"
        );
        assert_eq!(
            DateTime::parse("1969-12-31T23:59:59.250Z")
                .unwrap()
                .unix_millis(),
            -750
        );
        assert_eq!(
            DateTime::parse("1969-12-31T23:59:59.250Z")
                .unwrap()
                .to_string(),
            "1969-12-31T23:59:59.250Z"
        );
        let no_zone = DateTime::parse("2024-06-01T12:00").unwrap();
        assert_eq!(no_zone.offset_minutes(), None);
        assert_eq!(no_zone.to_string(), "2024-06-01T12:00:00.000");
    }

    #[test]
    fn rejects() {
        for bad in [
            "",
            "2010-02-19",
            "2010-13-19T14:54:23Z",
            "2010-02-30T14:54:23Z",
            "2010-02-19T24:54:23Z",
            "2010-02-19T14:54:23.Z",
            "2010-02-19T14:54:23X",
            "2010-02-19T14:54:23+8",
            "2010-02-19T14:54:23Zjunk",
            "2010/02/19T14:54:23Z",
            "201a-02-19T14:54:23Z",
        ] {
            assert!(DateTime::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn arithmetic_and_round_trip() {
        let t = DateTime::parse("2023-12-31T23:59:58.500-05:00").unwrap();
        let later = t.plus(Duration::from_millis(2_000));
        assert_eq!(later.to_string(), "2024-01-01T00:00:00.500-05:00");
        assert_eq!(later.minus(Duration::from_millis(2_000)), t);
        for ms in [-86_400_001i64, -1, 0, 951_782_400_000, 4_102_444_800_123] {
            let t = DateTime::from_unix_millis(ms, Some(-90));
            assert_eq!(DateTime::parse(&t.to_string()), Some(t));
        }
    }
}
