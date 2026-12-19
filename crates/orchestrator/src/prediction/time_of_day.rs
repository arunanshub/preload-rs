#![forbid(unsafe_code)]

//! How likely an app is to start at the next scan, judged by the local hour.
//!
//! People keep habits: the mail client at 9 on weekdays, a game on Saturday
//! evening. For each hour of the week the model counts scans and, for each
//! exe, the scans at which it started. Launches divided by scans is the
//! chance that it starts at a scan in that hour.

use crate::domain::{HourCounts, HourOfWeek};

/// Neighbouring hours count half, so a habit that drifts across the hour
/// boundary (9:55 one day, 10:05 the next) is still seen.
const NEIGHBOURS: [(isize, f32); 3] = [(-1, 0.5), (0, 1.0), (1, 0.5)];

/// The chance that an exe with `launches` starts at a scan in `hour`.
///
/// It combines two estimates. The same hour of the week sees weekly habits
/// but has little data. The same hour of every day has seven times the data
/// but blurs weekdays and weekends. Either can say the exe is needed.
pub fn launch_probability(launches: &HourCounts, scans: &HourCounts, hour: HourOfWeek) -> f32 {
    let week = rate(launches, scans, [hour]);
    let day = rate(launches, scans, (0..7).map(|day| hour.shifted(24 * day)));
    1.0 - (1.0 - week) * (1.0 - day)
}

fn rate(
    launches: &HourCounts,
    scans: &HourCounts,
    hours: impl IntoIterator<Item = HourOfWeek>,
) -> f32 {
    let mut launched = 0.0;
    let mut scanned = 0.0;
    for hour in hours {
        for (offset, weight) in NEIGHBOURS {
            launched += weight * launches.get(hour.shifted(offset));
            scanned += weight * scans.get(hour.shifted(offset));
        }
    }
    let rate = launched / scanned;
    if rate.is_finite() {
        rate.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::HOURS_PER_WEEK;
    use proptest::prelude::*;

    fn hour(index: usize) -> HourOfWeek {
        HourOfWeek::new(index).unwrap()
    }

    /// Ten weeks of scans, 180 an hour, and an app that started once every
    /// Monday at 9.
    fn monday_nine() -> (HourCounts, HourCounts) {
        let scans = HourCounts::from_array([1800.0; HOURS_PER_WEEK]);
        let mut launches = HourCounts::default();
        launches.add(hour(9), 10.0);
        (launches, scans)
    }

    // The point of the prior: the app should be expected on Monday at 9,
    // somewhat at 8 and 10, and on other mornings at 9, but not at night.
    #[test]
    fn a_weekly_habit_is_expected_at_its_hour() {
        let (launches, scans) = monday_nine();
        let monday_9 = launch_probability(&launches, &scans, hour(9));
        let monday_10 = launch_probability(&launches, &scans, hour(10));
        let tuesday_9 = launch_probability(&launches, &scans, hour(24 + 9));
        let monday_night = launch_probability(&launches, &scans, hour(22));

        // The same hour of the week: 10 launches in 1800 + 2 * 900 weighted
        // scans. The same hour of each day: 10 in 7 times as many.
        let week = 10.0 / 3600.0;
        let day = 10.0 / (7.0 * 3600.0);
        let expected = 1.0 - (1.0 - week) * (1.0 - day);
        assert!(
            (monday_9 - expected).abs() < 1e-6,
            "Monday 9: {monday_9}, expected {expected}"
        );
        assert!(
            (monday_10 - (1.0 - (1.0 - week / 2.0) * (1.0 - day / 2.0))).abs() < 1e-6,
            "the next hour should count the launch at half weight, got {monday_10}"
        );
        assert!(
            (tuesday_9 - day).abs() < 1e-6,
            "another day at 9 should see only the daily estimate, got {tuesday_9}"
        );
        assert_eq!(monday_night, 0.0, "nothing should be expected at 22");
    }

    // Before the model has seen any scan in an hour there is nothing to
    // divide by, and a fresh install must not prefetch at random.
    #[test]
    fn an_hour_never_scanned_expects_nothing() {
        let (launches, _) = monday_nine();
        let p = launch_probability(&launches, &HourCounts::default(), hour(9));
        assert_eq!(p, 0.0);
    }

    proptest! {
        // The planner multiplies these with Markov scores; a value outside
        // [0, 1] or NaN would corrupt every score it touches.
        #[test]
        fn the_probability_is_a_probability(
            launches in prop::array::uniform32(prop::num::f32::ANY),
            scans in prop::array::uniform32(prop::num::f32::ANY),
            at in 0..HOURS_PER_WEEK,
        ) {
            // Spread 32 generated values over the week, so that neighbouring
            // hours and days differ.
            let spread = |values: [f32; 32]| {
                let mut counts = [0.0; HOURS_PER_WEEK];
                for (i, value) in values.into_iter().enumerate() {
                    counts[i * 5 % HOURS_PER_WEEK] = value;
                }
                counts
            };
            let launches = HourCounts::from_array(spread(launches));
            let scans = HourCounts::from_array(spread(scans));
            let p = launch_probability(&launches, &scans, hour(at));
            prop_assert!((0.0..=1.0).contains(&p), "p = {}", p);
        }
    }
}
