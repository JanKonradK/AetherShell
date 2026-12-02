//! Manually entered shifts persisted as JSON.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;

use aether_types::{CalendarEvent, CalendarKind};
use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "manual_shifts.json";
const CALENDAR_NAME: &str = "Manual Shifts";
const COLOR: u32 = 0x6FCF97FF;

static WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ManualShift {
    title: String,
    start_epoch: i64,
    end_epoch: i64,
    location: String,
}

fn load(path: &Path) -> Result<Vec<ManualShift>, String> {
    match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(Vec::new()),
        Ok(raw) => serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("{FILE_NAME} is invalid: {e}")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("could not read {FILE_NAME}: {e}")),
    }
}

/// Append a shift. An unreadable existing file is an error rather than being overwritten.
pub fn add(path: &Path, title: &str, start_epoch: i64, end_epoch: i64, location: &str) -> Result<(), String> {
    if end_epoch <= start_epoch {
        return Err("shift must end after it starts".into());
    }
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut shifts = load(path)?;
    let title = match title.trim() {
        "" => "Shift",
        t => t,
    };
    shifts.push(ManualShift {
        title: title.to_string(),
        start_epoch,
        end_epoch,
        location: location.trim().to_string(),
    });
    let json = serde_json::to_vec_pretty(&shifts).map_err(|e| e.to_string())?;
    crate::write_atomic(path, &json).map_err(|e| format!("could not save {FILE_NAME}: {e}"))
}

/// Load shifts overlapping `[range_start, range_end]` as calendar events.
pub fn events(path: &Path, range_start: i64, range_end: i64) -> Result<Vec<CalendarEvent>, String> {
    Ok(load(path)?
        .into_iter()
        .filter(|s| s.end_epoch > s.start_epoch && s.end_epoch > range_start && s.start_epoch <= range_end)
        .map(|s| CalendarEvent {
            id: format!("manual-{}-{}-{:016x}", s.start_epoch, s.end_epoch, crate::ics::fnv1a(&s.title)),
            title: s.title,
            calendar_name: CALENDAR_NAME.to_string(),
            kind: CalendarKind::Custom,
            color_hex: COLOR,
            start_epoch: s.start_epoch,
            end_epoch: s.end_epoch,
            all_day: false,
            location: s.location,
            notes: String::new(),
        })
        .collect())
}
