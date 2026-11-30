//! A line with the date sits between messages from different days, and the first
//! message of a day starts a new group even right after the same person's (#718).

use super::*;
use chrono::{Duration, Local, NaiveTime, TimeZone};
use egui_kittest::kittest::Queryable;

fn text(id: u8, at: i64, text: &str) -> Msg {
    Msg {
        backfilled: false,
        id: [id; 32],
        person: ANN,
        at,
        reply_to: None,
        quoted_author: None,
        edit_of: None,
        body: Body::Text(text.into()),
        files: Vec::new(),
        live: None,
        sticker: None,
        replicas: Vec::new(),
        copy_files: Vec::new(),
    }
}

/// Local time on the day `days` before today. A time a clock change skips (midnight
/// on the DST day in some zones, like America/Santiago) moves an hour on, so it
/// stays on that day and the test runs in every zone.
fn at(days: i64, hour: u32, minute: u32) -> i64 {
    let day = Local::now().date_naive() - Duration::days(days);
    let time = day.and_time(NaiveTime::from_hms_opt(hour, minute, 0).unwrap());
    [time, time + Duration::hours(1)]
        .iter()
        .find_map(|time| Local.from_local_datetime(time).earliest())
        .expect("a valid local time")
        .timestamp()
}

#[test]
fn days_are_set_apart_by_a_dated_line() {
    let screenshots = std::env::var("RUSTTALK_TEST_SCREENSHOTS").ok();
    for dark in [true, false] {
        for size in [Vec2::new(390.0, 844.0), Vec2::new(1100.0, 700.0)] {
            let (mut h, _sent) = files_harness(dark);
            h.ctx.data_mut(|d| d.insert_temp(files_id(PROJECTS), false));
            h.set_size(size);
            let chat = (h.state_mut().as_mut().unwrap().servers[0].chats)
                .get_mut(&PROJECTS)
                .unwrap();
            chat.at_start = true;
            chat.merge(
                vec![
                    text(1, at(3, 10, 0), "Three days ago"),
                    text(2, at(3, 10, 1), "Same day, same group"),
                    text(3, at(1, 23, 58), "Late yesterday"),
                    // Three minutes on, but past midnight: a new day and group.
                    text(4, at(0, 0, 1), "Just after midnight"),
                ],
                false,
            );
            h.run_steps(6);
            if h.query_by_label_contains("Just after midnight").is_none() {
                // Phones start on the channel list.
                h.get_by_label_contains("projects").click();
                h.run_steps(6);
            }
            let three_days = super::super::day_name(
                Local::now().date_naive() - Duration::days(3),
                Local::now().date_naive(),
            );
            for line in [three_days.as_str(), t!("chat.yesterday"), t!("chat.today")] {
                assert!(h.query_by_label(line).is_some(), "{line} missing");
            }
            if let Some(dir) = &screenshots {
                let theme = if dark { "dark" } else { "light" };
                h.render()
                    .unwrap()
                    .save(format!("{dir}/day-lines-{}x{}-{theme}.png", size.x, size.y))
                    .unwrap();
            }
            // Each day starts its own group with the name and avatar; the same day doesn't.
            assert_eq!(h.query_all_by_label("Ann").count(), 3 * 2);
        }
    }
}

#[test]
fn a_day_reads_today_yesterday_or_its_date() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 29).unwrap();
    let day = |d| chrono::NaiveDate::from_ymd_opt(2026, 11, d).unwrap();
    assert_eq!(super::super::day_name(day(29), today), t!("chat.today"));
    assert_eq!(super::super::day_name(day(28), today), t!("chat.yesterday"));
    assert_eq!(super::super::day_name(day(2), today), "November 2, 2026");
    // Across a new year, yesterday is still yesterday.
    let new_year = chrono::NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
    let new_years_eve = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
    assert_eq!(
        super::super::day_name(new_years_eve, new_year),
        t!("chat.yesterday")
    );
    assert_eq!(
        super::super::day_name(day(30), new_year),
        "November 30, 2026"
    );
}
