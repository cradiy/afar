use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use log::{Log, Metadata, Record};

const DEFAULT_FILTER: &str = "warn,afar=info,afar_core=info";
const DEFAULT_RETENTION_DAYS: usize = 14;
const QUEUE_CAPACITY: usize = 1024;
const FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

pub(crate) fn default_log_dir() -> Option<PathBuf> {
    crate::startup::state_dir().map(|dir| dir.join("afar").join("logs"))
}

pub(crate) fn init(log_dir: Option<PathBuf>) -> Option<PathBuf> {
    let filter = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or(DEFAULT_FILTER),
    )
    .build();
    let max_level = filter.filter();
    let utc_offset_secs = detect_local_utc_offset();

    let mut active_path = None;
    let file_writer = log_dir.and_then(|dir| {
        let mut sink = DailyLogSink::new(dir.clone(), utc_offset_secs, DEFAULT_RETENTION_DAYS);
        let now = SystemTime::now();
        match sink.ensure_file(now) {
            Ok(path) => {
                active_path = Some(path);
                Some(FileWriter::spawn(sink))
            }
            Err(error) => {
                let _ = writeln!(
                    io::stderr(),
                    "Failed to open log file directory {}: {error}; continuing with stderr logging only",
                    dir.display()
                );
                None
            }
        }
    });

    let logger = AfarLogger {
        filter,
        utc_offset_secs,
        file_writer,
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(max_level);
        install_panic_hook();
    }
    active_path
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(target: "afar::panic", "{}", format_panic_message(info));
        log::logger().flush();
        previous(info);
    }));
}

fn format_panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    let thread = thread::current();
    let name = thread.name().unwrap_or("<unnamed>");
    let location = info.location().map_or_else(
        || "<unknown>".to_owned(),
        |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
    );
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "Box<dyn Any>".to_owned()
    };
    let backtrace = std::backtrace::Backtrace::force_capture();
    format!("thread '{name}' panicked at {location}:\n{payload}\nstack backtrace:\n{backtrace}")
}

struct AfarLogger {
    filter: env_logger::Logger,
    utc_offset_secs: i64,
    file_writer: Option<FileWriter>,
}

impl Log for AfarLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.filter.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if !self.filter.matches(record) {
            return;
        }
        let now = SystemTime::now();
        let line = format_log_line(now, self.utc_offset_secs, record);
        {
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(line.as_bytes());
        }
        if let Some(writer) = &self.file_writer {
            writer.enqueue(now, line);
        }
    }

    fn flush(&self) {
        let _ = io::stderr().lock().flush();
        if let Some(writer) = &self.file_writer {
            writer.flush();
        }
    }
}

enum LogMsg {
    Line { now: SystemTime, text: String },
    Flush(SyncSender<()>),
}

struct FileWriter {
    sender: SyncSender<LogMsg>,
    dropped: Arc<AtomicU64>,
}

impl FileWriter {
    fn spawn(mut sink: DailyLogSink) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<LogMsg>(QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let worker_dropped = dropped.clone();
        let _ = thread::Builder::new()
            .name("afar-log".into())
            .spawn(move || {
                let mut write_failed = false;
                while let Ok(msg) = receiver.recv() {
                    match msg {
                        LogMsg::Line { now, text } => {
                            let lost = worker_dropped.swap(0, Ordering::Relaxed);
                            if lost > 0 {
                                let ts = format_timestamp(now, sink.utc_offset_secs);
                                let warning = format!(
                                    "[{ts} WARN afar::logging] Dropped {lost} log entries while file sink queue was full\n"
                                );
                                if let Err(error) = sink.write_entry(now, &warning)
                                    && !write_failed
                                {
                                    write_failed = true;
                                    let _ = writeln!(io::stderr(), "Log file write failed: {error}");
                                }
                            }
                            match sink.write_entry(now, &text) {
                                Ok(()) => write_failed = false,
                                Err(error) if !write_failed => {
                                    write_failed = true;
                                    let _ = writeln!(io::stderr(), "Log file write failed: {error}");
                                }
                                Err(_) => {}
                            }
                        }
                        LogMsg::Flush(ack) => {
                            let _ = sink.flush_file();
                            let _ = ack.send(());
                        }
                    }
                }
                let _ = sink.flush_file();
            });
        Self { sender, dropped }
    }

    fn enqueue(&self, now: SystemTime, text: String) {
        if let Err(TrySendError::Full(_)) = self.sender.try_send(LogMsg::Line { now, text }) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.sender.try_send(LogMsg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(FLUSH_TIMEOUT);
        }
    }
}

struct DailyLogSink {
    dir: PathBuf,
    utc_offset_secs: i64,
    max_files: usize,
    current_day: Option<i64>,
    active_name: Option<String>,
    file: Option<File>,
    failed_day: Option<i64>,
}

impl DailyLogSink {
    fn new(dir: PathBuf, utc_offset_secs: i64, max_files: usize) -> Self {
        Self {
            dir,
            utc_offset_secs,
            max_files: max_files.max(1),
            current_day: None,
            active_name: None,
            file: None,
            failed_day: None,
        }
    }

    fn ensure_file(&mut self, now: SystemTime) -> io::Result<PathBuf> {
        let dt = civil_date_time(now, self.utc_offset_secs);
        let name = format_daily_filename(dt.year, dt.month, dt.day);
        let path = self.dir.join(&name);
        if self.current_day == Some(dt.day_index) && self.file.is_some() {
            return Ok(path);
        }
        if self.failed_day == Some(dt.day_index) {
            return Err(io::Error::other("daily log open already failed today"));
        }

        let open_result = (|| -> io::Result<File> {
            fs::create_dir_all(&self.dir)?;
            OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&path)
        })();
        match open_result {
            Ok(file) => {
                self.file = Some(file);
                self.current_day = Some(dt.day_index);
                self.active_name = Some(name);
                self.failed_day = None;
                self.prune_old_files();
                Ok(path)
            }
            Err(error) => {
                self.file = None;
                self.current_day = None;
                self.active_name = None;
                self.failed_day = Some(dt.day_index);
                Err(error)
            }
        }
    }

    fn write_entry(&mut self, now: SystemTime, text: &str) -> io::Result<()> {
        let dt = civil_date_time(now, self.utc_offset_secs);
        if self.current_day != Some(dt.day_index) || self.file.is_none() {
            self.ensure_file(now)?;
        }
        if let Some(file) = &mut self.file
            && let Err(error) = file.write_all(text.as_bytes())
        {
            self.file = None;
            self.current_day = None;
            return Err(error);
        }
        Ok(())
    }

    fn flush_file(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?;
        }
        Ok(())
    }

    fn prune_old_files(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut logs: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let file_name = entry.file_name();
                let name = file_name.to_str()?;
                if !is_daily_log_filename(name) {
                    return None;
                }
                let metadata = entry.metadata().ok()?;
                metadata.is_file().then(|| (name.to_owned(), entry.path()))
            })
            .collect();
        if logs.len() <= self.max_files {
            return;
        }
        logs.sort_by(|a, b| a.0.cmp(&b.0));
        let excess = logs.len() - self.max_files;
        for (name, path) in logs.into_iter().take(excess) {
            if self.active_name.as_deref() == Some(name.as_str()) {
                continue;
            }
            let _ = fs::remove_file(path);
        }
    }
}

fn is_daily_log_filename(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() != 19 || !name.starts_with("afar-") || !name.ends_with(".log") {
        return false;
    }
    let date = &bytes[5..15];
    if date[4] != b'-' || date[7] != b'-' {
        return false;
    }
    let digits = [&date[0..4], &date[5..7], &date[8..10]];
    if !digits
        .iter()
        .all(|part| part.iter().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let Ok(month) = std::str::from_utf8(&date[5..7]).unwrap_or("").parse::<u8>() else {
        return false;
    };
    let Ok(day) = std::str::from_utf8(&date[8..10]).unwrap_or("").parse::<u8>() else {
        return false;
    };
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn format_daily_filename(year: i64, month: u8, day: u8) -> String {
    format!("afar-{year:04}-{month:02}-{day:02}.log")
}

fn format_log_line(now: SystemTime, utc_offset_secs: i64, record: &Record<'_>) -> String {
    let timestamp = format_timestamp(now, utc_offset_secs);
    let target = if record.target().is_empty() {
        record.module_path().unwrap_or("")
    } else {
        record.target()
    };
    if target.is_empty() {
        format!("[{timestamp} {}] {}\n", record.level(), record.args())
    } else {
        format!(
            "[{timestamp} {} {target}] {}\n",
            record.level(),
            record.args()
        )
    }
}

fn format_timestamp(now: SystemTime, utc_offset_secs: i64) -> String {
    let dt = civil_date_time(now, utc_offset_secs);
    if utc_offset_secs == 0 {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, dt.millis
        )
    } else {
        let sign = if utc_offset_secs >= 0 { '+' } else { '-' };
        let abs = utc_offset_secs.unsigned_abs();
        let hours = abs / 3_600;
        let minutes = (abs % 3_600) / 60;
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{sign}{hours:02}:{minutes:02}",
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, dt.millis
        )
    }
}

struct CivilDateTime {
    day_index: i64,
    year: i64,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    millis: u16,
}

fn civil_date_time(now: SystemTime, utc_offset_secs: i64) -> CivilDateTime {
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let local_secs = (elapsed.as_secs() as i64).saturating_add(utc_offset_secs);
    let day_index = local_secs.div_euclid(86_400);
    let rem = local_secs.rem_euclid(86_400);
    let hour = (rem / 3_600) as u8;
    let minute = ((rem % 3_600) / 60) as u8;
    let second = (rem % 60) as u8;
    let millis = elapsed.subsec_millis() as u16;

    // Howard Hinnant's civil-from-days algorithm.
    let z = day_index + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    if month <= 2 {
        year += 1;
    }

    CivilDateTime {
        day_index,
        year,
        month,
        day,
        hour,
        minute,
        second,
        millis,
    }
}

fn detect_local_utc_offset() -> i64 {
    if let Ok(output) = Command::new("date").arg("+%z").output()
        && output.status.success()
        && let Some(offset) = parse_utc_offset(&String::from_utf8_lossy(&output.stdout))
    {
        return offset;
    }
    0
}

fn parse_utc_offset(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let sign = match trimmed.as_bytes().first() {
        Some(b'+') => 1_i64,
        Some(b'-') => -1_i64,
        _ => return None,
    };
    let rest = &trimmed[1..];
    let compact;
    let digits = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
        compact = format!("{}{}", &rest[..2], &rest[3..]);
        compact.as_str()
    } else {
        rest
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3_600 + minutes * 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_utc_offset_handles_valid_and_invalid_offsets() {
        assert_eq!(parse_utc_offset("+0800\n"), Some(8 * 3_600));
        assert_eq!(parse_utc_offset("-0530"), Some(-(5 * 3_600 + 30 * 60)));
        assert_eq!(parse_utc_offset("+00:00"), Some(0));
        assert_eq!(parse_utc_offset("+2400"), None);
        assert_eq!(parse_utc_offset("+0860"), None);
        assert_eq!(parse_utc_offset("UTC"), None);
    }

    #[test]
    fn daily_sink_rotates_at_local_midnight_and_prunes_only_old_daily_logs() {
        let dir = tempfile::tempdir().unwrap();
        let unrelated = dir.path().join("notes.log");
        fs::write(&unrelated, "keep me\n").unwrap();
        fs::write(dir.path().join("afar-2026-11-01.log"), "day1\n").unwrap();
        fs::write(dir.path().join("afar-2026-11-02.log"), "day2\n").unwrap();

        let utc_plus_8 = 8 * 3_600;
        // 2026-11-29 15:59:59 UTC == 2026-11-29 23:59:59 +08:00
        let before_midnight = UNIX_EPOCH + Duration::from_secs(1_795_967_999);
        // 2026-11-29 16:00:01 UTC == 2026-11-30 00:00:01 +08:00
        let after_midnight = UNIX_EPOCH + Duration::from_secs(1_795_968_001);

        let mut sink = DailyLogSink::new(dir.path().to_path_buf(), utc_plus_8, 3);
        sink.write_entry(before_midnight, "before midnight\n").unwrap();
        sink.write_entry(after_midnight, "after midnight\n").unwrap();
        sink.flush_file().unwrap();

        assert_eq!(
            fs::read_to_string(dir.path().join("afar-2026-11-29.log")).unwrap(),
            "before midnight\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("afar-2026-11-30.log")).unwrap(),
            "after midnight\n"
        );
        assert!(unrelated.exists(), "unrelated log file must not be pruned");
        assert!(!dir.path().join("afar-2026-11-01.log").exists());
        assert!(dir.path().join("afar-2026-11-02.log").exists());
    }

    #[test]
    fn file_writer_thread_flushes_queued_entries_to_daily_file() {
        let dir = tempfile::tempdir().unwrap();
        let utc_plus_8 = 8 * 3_600;
        let now = UNIX_EPOCH + Duration::from_secs(1_795_950_000);
        let dt = civil_date_time(now, utc_plus_8);
        let expected_path = dir
            .path()
            .join(format_daily_filename(dt.year, dt.month, dt.day));

        let sink = DailyLogSink::new(dir.path().to_path_buf(), utc_plus_8, 14);
        let writer = FileWriter::spawn(sink);
        writer.enqueue(now, "[line-1] first\n".to_owned());
        writer.enqueue(now, "[line-2] second\n".to_owned());
        writer.flush();

        let contents = fs::read_to_string(&expected_path).unwrap();
        assert_eq!(contents, "[line-1] first\n[line-2] second\n");
    }
}
