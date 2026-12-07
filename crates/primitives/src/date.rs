//! Dates as Discogs uses them: a release's, with unknown parts as zeros (`1999-03-00`,
//! `1999`), and the year and month a dump set is dated in; and a time in seconds since the
//! Unix epoch as a UTC date and time, and back.

/// The year of `released`: its first four digits, `None` when they aren't digits or are
/// all zero.
#[must_use]
pub fn year(released: &str) -> Option<u16> {
    let digits = released.get(..4)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&year| year != 0)
}

/// The seconds in a day; UTC as Unix time counts it has no leap seconds.
pub const DAY: i64 = 86_400;

/// A UTC date and time, to the second, in the proleptic Gregorian calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utc {
    /// The year, `2026`.
    pub year: i64,
    /// The month, from 1 to 12.
    pub month: u32,
    /// The day of the month, from 1.
    pub day: u32,
    /// The hour, from 0 to 23.
    pub hour: u32,
    /// The minute, from 0 to 59.
    pub minute: u32,
    /// The second, from 0 to 59.
    pub second: u32,
}

impl Utc {
    /// The UTC date and time of `unix_seconds`.
    ///
    /// # Panics
    ///
    /// Never: each part the calculation gives is in its range.
    #[must_use]
    pub fn from_unix(unix_seconds: i64) -> Self {
        let (year, month, day) = civil_from_days(unix_seconds.div_euclid(DAY));
        let of_day = unix_seconds.rem_euclid(DAY);
        // `of_day` is from 0 to 86,399, so each part fits.
        let part = |value: i64| u32::try_from(value).expect("a part of a day fits a u32");
        Self {
            year,
            month,
            day,
            hour: part(of_day / 3600),
            minute: part(of_day / 60 % 60),
            second: part(of_day % 60),
        }
    }

    /// The time in seconds since the Unix epoch. A day past its month's end counts on into
    /// the next month, so a reader that wants only real dates writes the result back with
    /// `from_unix` and compares.
    #[must_use]
    pub fn unix(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * DAY
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }
}

/// Howard Hinnant's `days_from_civil`: the days from 1970-01-01 to the date, with the year
/// starting in March so the leap day is the last.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let march_month = i64::from((month + 9) % 12);
    let day_of_year = (153 * march_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Howard Hinnant's `civil_from_days`: the year, month and day of the day `days` after
/// 1970-01-01, with the year starting in March so the leap day is the last.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = if march_month < 10 {
        march_month + 3
    } else {
        march_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    // `day_of_year` is from 0 to 365 (a `rem_euclid` of the era), so `march_month` is
    // from 0 to 11, `month` from 1 to 12 and `day` from 1 to 31: they always fit.
    let fit = |value: i64| u32::try_from(value).expect("civil_from_days gives parts that fit");
    (year, fit(month), fit(day))
}

/// The year and month (1 to 12), in UTC, of a time in seconds since the Unix epoch: which
/// of Discogs's yearly folders a set dated then is in.
#[must_use]
pub fn year_month(unix_seconds: i64) -> (i64, u32) {
    let (year, month, _) = civil_from_days(unix_seconds.div_euclid(DAY));
    (year, month)
}

#[cfg(test)]
mod tests {
    use super::{Utc, year, year_month};

    #[test]
    fn a_time_as_a_utc_date_and_time_and_back() {
        let utc = |year, month, day, hour, minute, second| Utc {
            year,
            month,
            day,
            hour,
            minute,
            second,
        };
        for (seconds, time) in [
            (0, utc(1970, 1, 1, 0, 0, 0)),
            (1_800_000_000, utc(2027, 1, 15, 8, 0, 0)),
            (1_798_761_599, utc(2026, 12, 31, 23, 59, 59)),
            (1_709_164_800 + 3_723, utc(2024, 2, 29, 1, 2, 3)),
            (-1, utc(1969, 12, 31, 23, 59, 59)),
        ] {
            assert_eq!(Utc::from_unix(seconds), time, "{seconds}");
            assert_eq!(time.unix(), seconds, "{seconds}");
        }
        // A date that doesn't exist is counted on from the month's start, as a reader that
        // writes the result back and compares can tell.
        let february_30 = utc(2026, 2, 30, 0, 0, 0);
        assert_eq!(Utc::from_unix(february_30.unix()), utc(2026, 3, 2, 0, 0, 0));
    }

    #[test]
    fn the_year_and_month_of_a_time() {
        assert_eq!(year_month(0), (1970, 1));
        // 2027-01-15 08:00 UTC, the made-up clock's start in the features tests.
        assert_eq!(year_month(1_800_000_000), (2027, 1));
        assert_eq!(year_month(1_794_355_200), (2026, 11));
        // The last second of 2026, and the first of 2027.
        assert_eq!(year_month(1_798_761_599), (2026, 12));
        assert_eq!(year_month(1_798_761_600), (2027, 1));
        // 2024-02-29, a leap day.
        assert_eq!(year_month(1_709_164_800), (2024, 2));
    }

    #[test]
    fn the_year_of_a_released_date_with_unknown_parts() {
        assert_eq!(year("1999-03-00"), Some(1999));
        assert_eq!(year("1999"), Some(1999));
        assert_eq!(year("2004-00-00"), Some(2004));
    }

    #[test]
    fn no_year_when_it_is_unknown() {
        for text in ["", "0000-00-00", "199", "unknown", "19x9"] {
            assert_eq!(year(text), None, "{text}");
        }
    }
}
