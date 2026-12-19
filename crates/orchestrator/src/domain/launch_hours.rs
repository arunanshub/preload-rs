#![forbid(unsafe_code)]

use jiff::ZonedDateTime;

pub const HOURS_PER_WEEK: usize = 7 * 24;

/// An hour of the local week: 0 is Monday from 00:00 to 00:59, and 167 is
/// Sunday from 23:00 to 23:59.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HourOfWeek(u8);

impl HourOfWeek {
    pub fn new(index: usize) -> Option<Self> {
        (index < HOURS_PER_WEEK).then_some(Self(index as u8))
    }

    /// The hour of the week that `time` falls in, in its own time zone.
    pub fn of(time: &ZonedDateTime) -> Self {
        let day = time.weekday().to_monday_zero_offset() as usize;
        Self((day * 24 + time.hour() as usize) as u8)
    }

    pub fn index(self) -> usize {
        self.0 as usize
    }

    /// The hour `hours` later, wrapping from Sunday into Monday. Negative
    /// values go back.
    pub fn shifted(self, hours: isize) -> Self {
        let week = HOURS_PER_WEEK as isize;
        Self((self.0 as isize + hours).rem_euclid(week) as u8)
    }
}

/// A count for each hour of the week, which fades as the model ages.
#[derive(Debug, Clone, PartialEq)]
pub struct HourCounts(Box<[f32; HOURS_PER_WEEK]>);

impl Default for HourCounts {
    fn default() -> Self {
        Self(Box::new([0.0; HOURS_PER_WEEK]))
    }
}

impl HourCounts {
    /// Counts read back from a saved state. A count that is negative or not a
    /// number, which only a damaged file holds, becomes zero, since it would
    /// otherwise stay wrong forever.
    pub fn from_array(counts: [f32; HOURS_PER_WEEK]) -> Self {
        Self(Box::new(counts.map(|count| {
            // `max` drops NaN as well as negative counts.
            if count.is_finite() {
                count.max(0.0)
            } else {
                0.0
            }
        })))
    }

    pub fn as_array(&self) -> &[f32; HOURS_PER_WEEK] {
        &self.0
    }

    pub fn get(&self, hour: HourOfWeek) -> f32 {
        self.0[hour.index()]
    }

    pub fn add(&mut self, hour: HourOfWeek, amount: f32) {
        self.0[hour.index()] += amount;
    }

    /// Multiply every count by `factor`.
    pub fn scale(&mut self, factor: f32) {
        for count in self.0.iter_mut() {
            *count *= factor;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|count| *count == 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    /// The buckets must follow the local clock: a user who opens their
    /// editor at 9 in the morning in Kolkata wants the 9 o'clock bucket, not
    /// the one for 3:30 UTC.
    #[test]
    fn an_hour_of_the_week_follows_the_local_clock() {
        let monday_9am = date(2026, 12, 14)
            .at(9, 15, 0, 0)
            .in_tz("Asia/Kolkata")
            .unwrap();
        assert_eq!(HourOfWeek::of(&monday_9am).index(), 9);

        let sunday_late = date(2026, 12, 20).at(23, 59, 0, 0).in_tz("UTC").unwrap();
        assert_eq!(HourOfWeek::of(&sunday_late).index(), 167);
    }

    #[test]
    fn adding_hours_wraps_around_the_week() {
        let monday_midnight = HourOfWeek::new(0).unwrap();
        assert_eq!(monday_midnight.shifted(-1).index(), 167, "back into Sunday");
        assert_eq!(monday_midnight.shifted(168 + 2).index(), 2);
        assert_eq!(HourOfWeek::new(167).unwrap().shifted(1).index(), 0);
        assert_eq!(HourOfWeek::new(168), None);
    }

    #[test]
    fn damaged_counts_load_as_zero() {
        let mut saved = [1.0; HOURS_PER_WEEK];
        saved[0] = f32::NAN;
        saved[1] = -2.0;
        saved[2] = f32::INFINITY;
        let counts = HourCounts::from_array(saved);
        assert_eq!(&counts.as_array()[..4], &[0.0, 0.0, 0.0, 1.0]);
    }
}
