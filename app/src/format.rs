//! Numbers and dates, as shown to users

use dsw_core::{Amount, TICKER, client::Birthday, engine::unix_time};

pub fn coins(amount: Amount) -> String {
    format!("{amount} {TICKER}")
}

#[cfg(feature = "swap")]
pub fn number(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (idx, digit) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[cfg(feature = "swap")]
pub fn sats(value: u64) -> String {
    format!("{} sats", number(value))
}

#[cfg(feature = "swap")]
/// Sats per coin, with a fraction only where it matters
pub fn price(price: f64) -> String {
    let price = if price < 100.0 {
        let text = format!("{price:.4}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        number(price.round() as u64)
    };
    format!("{price} sats per {TICKER}")
}

/// Year, month and day of a Unix time, in UTC
fn civil(time: u64) -> (i64, u32, u32) {
    // Algorithm by Howard Hinnant, `civil_from_days`
    let days = (time / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524
        - day_of_era / 146_096)
        / 365;
    let day_of_year =
        day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Unix time when a day starts in UTC. `None` if there is no such day.
fn from_civil(year: i64, month: u32, day: u32) -> Option<u64> {
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    let shifted_year = year - i64::from(month <= 2);
    let era = shifted_year / 400;
    let year_of_era = shifted_year % 400;
    let shifted_month = i64::from((month + 9) % 12);
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era =
        year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let time =
        u64::try_from(era * 146_097 + day_of_era - 719_468).ok()? * 86_400;
    // Rejects the 31st of February and such
    (civil(time) == (year, month, day)).then_some(time)
}

pub fn date(time: u64) -> String {
    let (year, month, day) = civil(time);
    format!("{year}-{month:02}-{day:02}")
}

pub fn date_time(time: u64) -> String {
    let minutes = time / 60;
    let (hour, minute) = (minutes / 60 % 24, minutes % 60);
    format!("{} {hour:02}:{minute:02} UTC", date(time))
}

pub fn ago(time: u64) -> String {
    ago_from(time, unix_time())
}

fn ago_from(time: u64, now: u64) -> String {
    let minutes = now.saturating_sub(time) / 60;
    match minutes {
        0 => "Just now".to_owned(),
        1..60 => format!("{minutes} min ago"),
        60..1_440 => format!("{} h ago", minutes / 60),
        1_440..2_880 => "Yesterday".to_owned(),
        2_880..10_080 => format!("{} days ago", minutes / 1_440),
        _ => date(time),
    }
}

/// The start and end of an address, which is enough to recognize it
pub fn short(address: &str) -> String {
    if address.len() <= 24 || !address.is_ascii() {
        return address.to_owned();
    }
    format!("{}…{}", &address[..12], &address[address.len() - 8..])
}

/// A block height, or a date like 2026-12-24. Nothing means unknown.
pub fn parse_birthday(input: &str) -> Result<Option<Birthday>, &'static str> {
    const DAY: u64 = 86_400;
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    if let Ok(height) = input.replace([',', ' '], "").parse() {
        return Ok(Some(Birthday::Height(height)));
    }
    let parts: Vec<_> = input.split('-').collect();
    let time = match parts[..] {
        [year, month, day] => year
            .parse()
            .ok()
            .zip(month.parse().ok())
            .zip(day.parse().ok())
            .and_then(|((year, month), day)| from_civil(year, month, day)),
        _ => None,
    };
    // The day may have started earlier where the user was
    time.map(|time| Some(Birthday::Time(time.saturating_sub(DAY))))
        .ok_or("Enter a block height, or a date like 2026-12-24")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date_time(951_782_399), "2000-02-28 23:59 UTC");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(from_civil(2000, 2, 29), Some(951_782_400));
        assert_eq!(from_civil(2001, 2, 29), None);
        assert_eq!(ago_from(1_000, 1_030), "Just now");
        assert_eq!(ago_from(2_000, 1_000), "Just now");
        assert_eq!(ago_from(0, 7_200), "2 h ago");
        for time in (0..200_000).map(|day| day * 86_400) {
            let (year, month, day) = civil(time);
            assert_eq!(from_civil(year, month, day), Some(time));
        }
    }

    #[cfg(feature = "swap")]
    #[test]
    fn numbers() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1_000), "1,000");
        assert_eq!(number(1_234_567), "1,234,567");
        assert!(price(0.5).starts_with("0.5 sats"));
        assert!(price(20.0).starts_with("20 sats"));
        assert!(price(12_345.6).starts_with("12,346 sats"));
    }

    #[test]
    fn birthdays() {
        assert_eq!(parse_birthday("  "), Ok(None));
        assert_eq!(
            parse_birthday("12,345"),
            Ok(Some(Birthday::Height(12_345)))
        );
        assert_eq!(
            parse_birthday("2000-03-01"),
            Ok(Some(Birthday::Time(951_782_400)))
        );
        assert!(parse_birthday("yesterday").is_err());
        assert!(parse_birthday("2026-13-01").is_err());
    }
}
