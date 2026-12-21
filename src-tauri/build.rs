use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    // Build date shown in About (same as astragal / beckwell), embedded in UTC.
    // SOURCE_DATE_EPOCH wins when set (the reproducible-builds convention)
    let epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });
    println!("cargo:rustc-env=DAGSCAPE_BUILD_DATE={}", format_utc(epoch));
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    // tauri-build emits rerun-if-changed only for the config files and the like, so a build that
    // changes only the sources would not rerun build.rs and keep a stale date. A path that does not
    // exist makes it run every time
    println!("cargo:rerun-if-changed=build-date.always-rerun");
    tauri_build::build()
}

// Unix time to "YYYY-MM-DD HH:MM" (UTC) (the date math is Howard Hinnant's civil_from_days)
fn format_utc(epoch: u64) -> String {
    let days = (epoch / 86_400) as i64;
    let seconds = epoch % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds / 3_600,
        seconds % 3_600 / 60
    )
}
