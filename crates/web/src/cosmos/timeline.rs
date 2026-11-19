//! Store timestamp parsing/formatting (`StoreInstant`) and chronological interleaving of
//! transcript rows with peer whispers (`StreamItem`, `interleave`).

use crate::bootstrap::{TranscriptRow, WhisperView, WorkspaceEditPillView};

/// Maximum supported UTC instant (`9999-12-31T23:59:59Z`), keeping ISO-8601 years 4-digit.
const MAX_VALID_UNIX_SECONDS: u64 = 253_402_300_799;

/// A store timestamp (`<unix seconds>.<nanos>Z`), rendered without reading any clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreInstant {
    unix_seconds: u64,
}

impl StoreInstant {
    pub fn parse(raw: &str) -> Option<Self> {
        let (seconds, nanos) = raw.strip_suffix('Z')?.split_once('.')?;
        if nanos.is_empty() || !nanos.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let unix_seconds: u64 = seconds.parse().ok()?;
        if unix_seconds > MAX_VALID_UNIX_SECONDS {
            return None;
        }
        Some(Self { unix_seconds })
    }

    /// `(year, month, day)` of the UTC civil date (Hinnant's days-to-civil).
    fn civil_date(self) -> (i64, u64, u64) {
        let days = (self.unix_seconds / 86_400) as i64 + 719_468;
        let era = days.div_euclid(146_097);
        let day_of_era = days.rem_euclid(146_097) as u64;
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = year_of_era as i64 + era * 400 + i64::from(month <= 2);
        (year, month, day)
    }

    fn time_of_day(self) -> (u64, u64, u64) {
        let secs = self.unix_seconds % 86_400;
        (secs / 3_600, secs % 3_600 / 60, secs % 60)
    }

    /// `datetime` attribute value.
    pub fn iso(self) -> String {
        let (year, month, day) = self.civil_date();
        let (hour, minute, second) = self.time_of_day();
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    }

    /// Visible label.
    pub fn clock(self) -> String {
        let (hour, minute, _) = self.time_of_day();
        format!("{hour:02}:{minute:02} UTC")
    }

    /// Visible date and time label (`YYYY-MM-DD · HH:MM UTC`).
    pub fn stamp(self) -> String {
        let (year, month, day) = self.civil_date();
        let (hour, minute, _) = self.time_of_day();
        format!("{year:04}-{month:02}-{day:02} · {hour:02}:{minute:02} UTC")
    }
}

/// Sort key of a store instant (`<secs>.<nanos>Z`): finer than [`StoreInstant`], whose seconds
/// cannot order a whisper against the canal line posted in the same wake.
pub(super) fn instant_key(raw: &str) -> Option<(u64, u32)> {
    let (seconds, nanos) = raw.strip_suffix('Z')?.split_once('.')?;
    if nanos.is_empty() || nanos.len() > 9 || !nanos.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let unix_seconds: u64 = seconds.parse().ok()?;
    if unix_seconds > MAX_VALID_UNIX_SECONDS {
        return None;
    }
    let scale = 10u32.pow(9 - nanos.len() as u32);
    Some((unix_seconds, nanos.parse::<u32>().ok()? * scale))
}

/// One entry of the stream: a canal line, a run of whispers, or a workspace edit pill.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum StreamItem<'a> {
    Row(&'a TranscriptRow),
    Murmur(Vec<&'a WhisperView>),
    EditPill(&'a WorkspaceEditPillView),
}

fn drain_aux_before<'a>(
    items: &mut Vec<StreamItem<'a>>,
    pending_whispers: &mut std::iter::Peekable<std::vec::IntoIter<&'a WhisperView>>,
    pending_edits: &mut std::iter::Peekable<std::vec::IntoIter<&'a WorkspaceEditPillView>>,
    cutoff: Option<(u64, u32)>,
) {
    let mut whisper_run: Vec<&'a WhisperView> = Vec::new();
    let flush_whispers = |items: &mut Vec<StreamItem<'a>>, run: &mut Vec<&'a WhisperView>| {
        if !run.is_empty() {
            items.push(StreamItem::Murmur(std::mem::take(run)));
        }
    };

    loop {
        let next_w = pending_whispers
            .peek()
            .and_then(|w| instant_key(&w.created_at))
            .filter(|k| cutoff.is_none_or(|c| *k <= c));
        // Unparseable whisper timestamps match legacy behavior (`None <= row_key`).
        let has_unparsed_w = pending_whispers
            .peek()
            .is_some_and(|w| instant_key(&w.created_at).is_none());
        let next_e = pending_edits
            .peek()
            .and_then(|e| instant_key(&e.created_at))
            .filter(|k| cutoff.is_none_or(|c| *k <= c));

        if has_unparsed_w {
            if let Some(w) = pending_whispers.next() {
                whisper_run.push(w);
            }
            continue;
        }
        match (next_w, next_e) {
            (Some(wk), Some(ek)) => {
                if wk <= ek {
                    if let Some(w) = pending_whispers.next() {
                        whisper_run.push(w);
                    }
                } else {
                    flush_whispers(items, &mut whisper_run);
                    if let Some(e) = pending_edits.next() {
                        items.push(StreamItem::EditPill(e));
                    }
                }
            }
            (Some(_), None) => {
                if let Some(w) = pending_whispers.next() {
                    whisper_run.push(w);
                }
            }
            (None, Some(_)) => {
                flush_whispers(items, &mut whisper_run);
                if let Some(e) = pending_edits.next() {
                    items.push(StreamItem::EditPill(e));
                }
            }
            (None, None) => break,
        }
    }
    flush_whispers(items, &mut whisper_run);
}

/// Canal rows, whispers, and workspace edit pills in time order. A whisper or workspace edit at
/// a row's instant comes before it (it ran inside the wake that posted the row); whispers with
/// no row or edit between them form one murmur. Edit pills without a parseable timestamp are
/// appended at the end.
pub(super) fn interleave<'a>(
    rows: &'a [TranscriptRow],
    whispers: &'a [WhisperView],
    edits: &'a [WorkspaceEditPillView],
) -> Vec<StreamItem<'a>> {
    let mut ordered_whispers: Vec<&WhisperView> = whispers.iter().collect();
    ordered_whispers.sort_by_key(|whisper| instant_key(&whisper.created_at));
    let mut dated_edits: Vec<&WorkspaceEditPillView> = Vec::new();
    let mut undated_edits: Vec<&WorkspaceEditPillView> = Vec::new();
    for edit in edits {
        if instant_key(&edit.created_at).is_some() {
            dated_edits.push(edit);
        } else {
            undated_edits.push(edit);
        }
    }
    dated_edits.sort_by_key(|edit| instant_key(&edit.created_at));

    let mut pending_whispers = ordered_whispers.into_iter().peekable();
    let mut pending_edits = dated_edits.into_iter().peekable();
    let mut items = Vec::with_capacity(rows.len() + whispers.len() + edits.len());

    for row in rows {
        let row_key = instant_key(&row.created_at);
        if let Some(rk) = row_key {
            drain_aux_before(
                &mut items,
                &mut pending_whispers,
                &mut pending_edits,
                Some(rk),
            );
        } else {
            let run: Vec<&WhisperView> = std::iter::from_fn(|| {
                pending_whispers.next_if(|w| instant_key(&w.created_at) <= row_key)
            })
            .collect();
            if !run.is_empty() {
                items.push(StreamItem::Murmur(run));
            }
        }
        items.push(StreamItem::Row(row));
    }

    drain_aux_before(&mut items, &mut pending_whispers, &mut pending_edits, None);
    for edit in undated_edits {
        items.push(StreamItem::EditPill(edit));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap::TranscriptRole;

    #[test]
    fn store_instants_render_as_iso_datetime_and_utc_clock() {
        let instant = StoreInstant::parse("1790880853.423903916Z").expect("epoch instant");
        assert_eq!(instant.iso(), "2026-10-01T18:54:13Z");
        assert_eq!(instant.clock(), "18:54 UTC");
        assert_eq!(instant.stamp(), "2026-10-01 · 18:54 UTC");
        assert_eq!(
            StoreInstant::parse("0.000000000Z").map(|i| i.iso()),
            Some("1970-01-01T00:00:00Z".to_string())
        );
        for bad in ["", "1790880853", "1790880853Z", "1790880853.Z", "nope.0Z"] {
            assert_eq!(StoreInstant::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn store_instant_rejects_years_beyond_9999() {
        assert_eq!(
            StoreInstant::parse("253402300799.0Z").map(StoreInstant::iso),
            Some("9999-12-31T23:59:59Z".to_string())
        );
        assert_eq!(StoreInstant::parse("253402300800.0Z"), None);
        assert_eq!(StoreInstant::parse("18446744073709551615.0Z"), None);
        assert_eq!(instant_key("253402300800.0Z"), None);
        assert_eq!(instant_key("18446744073709551615.0Z"), None);
    }

    fn row(id: &str, at: &str) -> TranscriptRow {
        TranscriptRow {
            id: id.into(),
            role: TranscriptRole::User,
            body: String::new(),
            agent_id: None,
            created_at: at.into(),
            turn_status: None,
            attachments: Vec::new(),
        }
    }

    fn whisper(id: &str, at: &str) -> WhisperView {
        WhisperView {
            id: id.into(),
            from_agent_id: "a".into(),
            to_agent_id: "b".into(),
            body: String::new(),
            created_at: at.into(),
        }
    }

    /// `R:<id>` for a row, `M:<id>,<id>` for a murmur, `E:<id>` for an edit pill.
    fn shape(items: &[StreamItem<'_>]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                StreamItem::Row(row) => format!("R:{}", row.id),
                StreamItem::Murmur(run) => format!(
                    "M:{}",
                    run.iter()
                        .map(|w| w.id.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                StreamItem::EditPill(edit) => format!("E:{}", edit.id),
            })
            .collect()
    }

    fn edit(id: &str, at: &str) -> WorkspaceEditPillView {
        WorkspaceEditPillView {
            id: id.into(),
            created_at: at.into(),
            ..Default::default()
        }
    }

    #[test]
    fn instant_keys_order_within_a_second() {
        assert!(instant_key("10.000000002Z") > instant_key("10.000000001Z"));
        assert_eq!(instant_key("10.5Z"), Some((10, 500_000_000)));
        assert!(instant_key("11.0Z") > instant_key("10.999999999Z"));
        for bad in ["", "10Z", "10.Z", "10.1", "10.1234567890Z", "x.1Z"] {
            assert_eq!(instant_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn whispers_take_their_place_between_rows_and_runs_fold() {
        let rows = [row("m1", "10.0Z"), row("m2", "20.0Z")];
        let whispers = [
            whisper("w1", "12.0Z"),
            whisper("w2", "15.000000001Z"),
            whisper("w3", "25.0Z"),
        ];
        assert_eq!(
            shape(&interleave(&rows, &whispers, &[])),
            ["R:m1", "M:w1,w2", "R:m2", "M:w3"]
        );
    }

    #[test]
    fn workspace_edits_interleave_chronologically_with_rows_and_whispers() {
        let rows = [row("u1", "10.0Z"), row("a1", "20.0Z"), row("u2", "30.0Z")];
        let whispers = [whisper("w1", "14.0Z"), whisper("w2", "18.0Z")];
        let edits = [edit("e1", "16.0Z"), edit("e2", "35.0Z")];
        assert_eq!(
            shape(&interleave(&rows, &whispers, &edits)),
            ["R:u1", "M:w1", "E:e1", "M:w2", "R:a1", "R:u2", "E:e2"]
        );
    }

    #[test]
    fn a_whisper_at_a_rows_instant_comes_before_it() {
        let rows = [row("m1", "10.000000001Z")];
        let whispers = [whisper("w1", "10.000000001Z")];
        assert_eq!(shape(&interleave(&rows, &whispers, &[])), ["M:w1", "R:m1"]);
    }

    #[test]
    fn whispers_are_ordered_even_when_given_out_of_order() {
        let rows = [row("m1", "30.0Z")];
        let whispers = [whisper("w2", "20.0Z"), whisper("w1", "10.0Z")];
        assert_eq!(
            shape(&interleave(&rows, &whispers, &[])),
            ["M:w1,w2", "R:m1"]
        );
    }

    #[test]
    fn without_whispers_the_stream_is_the_transcript() {
        let rows = [row("m1", "10.0Z"), row("m2", "20.0Z")];
        assert_eq!(shape(&interleave(&rows, &[], &[])), ["R:m1", "R:m2"]);
    }

    #[test]
    fn whispers_alone_are_one_murmur() {
        let whispers = [whisper("w1", "10.0Z"), whisper("w2", "11.0Z")];
        assert_eq!(shape(&interleave(&[], &whispers, &[])), ["M:w1,w2"]);
    }
}
