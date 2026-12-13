use std::{
    collections::HashMap,
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    thread,
    time::Duration,
};

use chrono::Local;
use windows::Win32::{
    Foundation::CloseHandle,
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Variant::VARIANT,
    },
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ProcessIdPropertyId,
        UIA_TextControlTypeId,
    },
};

pub struct CaptureConfig {
    pub output_dir: PathBuf,
    pub save_plain: bool,
    pub save_timestamped: bool,
    pub buffer_size: usize,
}

pub enum CaptureEvent {
    Started(Vec<PathBuf>),
    Status(String),
    /// 已进入暂停：程序继续运行，但停止写入新字幕。
    Paused,
    /// 已恢复记录。
    Resumed,
    Caption { timestamp: String, text: String },
    Stopped(Result<(), String>),
}

pub fn run(
    config: CaptureConfig,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    sender: Sender<CaptureEvent>,
) {
    let result = run_inner(config, &stop, &paused, &sender).map_err(|error| error.to_string());
    let _ = sender.send(CaptureEvent::Stopped(result));
}

fn run_inner(
    config: CaptureConfig,
    stop: &AtomicBool,
    paused: &AtomicBool,
    sender: &Sender<CaptureEvent>,
) -> Result<(), Box<dyn std::error::Error>> {
    let session = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let mut paths = Vec::new();
    let mut plain = None;
    let mut timestamped = None;

    if config.save_plain {
        let path = config
            .output_dir
            .join(format!("实时字幕_{session}_无时间戳.txt"));
        plain = Some(BufWriter::new(File::create(&path)?));
        paths.push(path);
    }
    if config.save_timestamped {
        let path = config
            .output_dir
            .join(format!("实时字幕_{session}_带时间戳.txt"));
        timestamped = Some(BufWriter::new(File::create(&path)?));
        paths.push(path);
    }
    let _ = sender.send(CaptureEvent::Started(paths));

    let _com = ComApartment::initialize()?;
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    let mut last_pid = None;
    let mut previous: HashMap<String, String> = HashMap::new();
    let mut baseline_initialized = false;
    let mut reported_missing = false;
    let mut segmenter = PunctuationSegmenter::with_capacity(config.buffer_size);
    // 记录上一轮循环是否为暂停态，用于只在状态“切换”时发通知/刷写尾部。
    let mut was_paused = paused.load(Ordering::Relaxed);
    if was_paused {
        let _ = sender.send(CaptureEvent::Paused);
    }

    while !stop.load(Ordering::Relaxed) {
        let is_paused = paused.load(Ordering::Relaxed);

        // 暂停/继续状态切换：暂停时把已有缓冲刷入文件，保证不丢失已采集内容。
        // 基线在暂停期间持续滚动更新，因此继续后只记录“新的增量”。
        if is_paused != was_paused {
            if is_paused {
                // 进入暂停：把暂停前已采集但尚未成句的缓冲刷入文件，保证不丢失；
                // 注意这里不清空基线，暂停期间仍会滚动更新它。
                if let Some(segment) = segmenter.finish() {
                    write_segment(&segment, &mut plain, &mut timestamped, sender)?;
                }
                let _ = sender.send(CaptureEvent::Paused);
            } else {
                // 恢复：基线在暂停期间已被持续更新为“当前屏幕文本”，
                // 因此恢复后只会记录新的增量，既不重复也不丢失。
                let _ = sender.send(CaptureEvent::Resumed);
            }
            reported_missing = false;
            was_paused = is_paused;
        }

        let pid = find_live_captions_process();
        if pid.is_none() {
            if !is_paused && last_pid.take().is_some()
                && let Some(segment) = segmenter.finish()
            {
                write_segment(&segment, &mut plain, &mut timestamped, sender)?;
                previous.clear();
                baseline_initialized = false;
            }
            if !reported_missing {
                let _ = sender.send(CaptureEvent::Status(
                    "未找到 Windows 实时字幕，请按 Win + Ctrl + L 开启。".into(),
                ));
                reported_missing = true;
            }
            interruptible_pause(stop, Duration::from_millis(800));
            continue;
        }

        let pid = pid.expect("checked above");
        if last_pid != Some(pid) {
            if !is_paused && last_pid.is_some()
                && let Some(segment) = segmenter.finish()
            {
                write_segment(&segment, &mut plain, &mut timestamped, sender)?;
            }
            previous.clear();
            baseline_initialized = false;
            last_pid = Some(pid);
            reported_missing = false;
            let _ = sender.send(CaptureEvent::Status("已连接，正在等待字幕……".into()));
        }

        match read_text_elements(&automation, pid) {
            Ok(current) => {
                // 无论是否暂停都持续滚动更新基线：暂停期间把屏幕上出现的字幕
                // 吸收进基线但不写入文件，这样恢复后不会把它们当作新增内容重复写入。
                let first_scan = !baseline_initialized;
                if !is_paused {
                    for (key, text) in &current {
                        let delta = previous
                            .get(key)
                            .and_then(|old| extract_delta(old, text))
                            .or_else(|| {
                                (!first_scan && !previous.contains_key(key)).then(|| text.clone())
                            });
                        if let Some(delta) = delta.filter(|value| is_caption_text(value)) {
                            for segment in segmenter.push(&delta) {
                                write_segment(&segment, &mut plain, &mut timestamped, sender)?;
                            }
                        }
                    }
                }
                previous = current;
                baseline_initialized = true;
            }
            Err(error) => {
                let _ = sender.send(CaptureEvent::Status(format!(
                    "读取实时字幕失败（请确认两个程序权限级别一致）：{error}"
                )));
            }
        }
        interruptible_pause(stop, Duration::from_millis(250));
    }

    if let Some(segment) = segmenter.finish() {
        write_segment(&segment, &mut plain, &mut timestamped, sender)?;
    }
    if let Some(file) = &mut plain {
        file.flush()?;
    }
    if let Some(file) = &mut timestamped {
        file.flush()?;
    }
    Ok(())
}

fn write_segment(
    text: &str,
    plain: &mut Option<BufWriter<File>>,
    timestamped: &mut Option<BufWriter<File>>,
    sender: &Sender<CaptureEvent>,
) -> std::io::Result<()> {
    let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    if let Some(file) = plain {
        writeln!(file, "{text}")?;
        file.flush()?;
    }
    if let Some(file) = timestamped {
        writeln!(file, "[{timestamp}] {text}")?;
        file.flush()?;
    }
    let _ = sender.send(CaptureEvent::Caption {
        timestamp,
        text: text.to_owned(),
    });
    Ok(())
}

struct PunctuationSegmenter {
    buffer: String,
    max_chars: usize,
}

impl Default for PunctuationSegmenter {
    fn default() -> Self {
        Self::with_capacity(1024)
    }
}

impl PunctuationSegmenter {
    fn with_capacity(max_chars: usize) -> Self {
        Self {
            buffer: String::new(),
            max_chars: max_chars.max(1),
        }
    }

    fn push(&mut self, fragment: &str) -> Vec<String> {
        self.append(fragment.trim());
        let mut segments = Vec::new();

        while let Some(boundary) = self.next_boundary() {
            let segment = self.buffer[..boundary].trim().to_owned();
            self.buffer.drain(..boundary);
            if !segment.is_empty() {
                segments.push(segment);
            }
        }
        while self.buffer.chars().count() >= self.max_chars {
            let boundary = byte_index_after_chars(&self.buffer, self.max_chars);
            let segment = self.buffer[..boundary].trim().to_owned();
            self.buffer.drain(..boundary);
            if !segment.is_empty() {
                segments.push(segment);
            }
        }
        segments
    }

    fn finish(&mut self) -> Option<String> {
        let segment = self.buffer.trim().to_owned();
        self.buffer.clear();
        (!segment.is_empty()).then_some(segment)
    }

    fn append(&mut self, fragment: &str) {
        if fragment.is_empty() {
            return;
        }
        let needs_space = self
            .buffer
            .chars()
            .next_back()
            .zip(fragment.chars().next())
            .is_some_and(|(left, right)| {
                left.is_ascii_alphanumeric() && right.is_ascii_alphanumeric()
            });
        if needs_space {
            self.buffer.push(' ');
        }
        self.buffer.push_str(fragment);
    }

    fn next_boundary(&self) -> Option<usize> {
        let mut boundary = None;
        for (index, character) in self.buffer.char_indices() {
            if boundary.is_none() {
                if is_line_break_punctuation(character) {
                    boundary = Some(index + character.len_utf8());
                }
            } else if is_trailing_punctuation(character) || character.is_whitespace() {
                boundary = Some(index + character.len_utf8());
            } else {
                break;
            }
        }
        boundary
    }
}

fn byte_index_after_chars(value: &str, count: usize) -> usize {
    value
        .char_indices()
        .nth(count)
        .map_or(value.len(), |(index, _)| index)
}

fn is_line_break_punctuation(character: char) -> bool {
    matches!(
        character,
        '，' | '。' | '！' | '？' | '；' | '：' | ',' | '.' | '!' | '?' | ';' | ':'
    )
}

fn is_trailing_punctuation(character: char) -> bool {
    is_line_break_punctuation(character)
        || matches!(character, '"' | '\'' | '”' | '’' | ')' | '）' | ']' | '】')
}

struct ComApartment;

impl ComApartment {
    fn initialize() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn find_live_captions_process() -> Option<u32> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()? };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;

    if unsafe { Process32FirstW(snapshot, &mut entry).is_ok() } {
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|value| *value == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if name.eq_ignore_ascii_case("LiveCaptions.exe") {
                found = Some(entry.th32ProcessID);
                break;
            }
            if unsafe { Process32NextW(snapshot, &mut entry).is_err() } {
                break;
            }
        }
    }
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    found
}

fn read_text_elements(
    automation: &IUIAutomation,
    pid: u32,
) -> windows::core::Result<HashMap<String, String>> {
    unsafe {
        let root = automation.GetRootElement()?;
        let process_condition = automation
            .CreatePropertyCondition(UIA_ProcessIdPropertyId, &VARIANT::from(pid as i32))?;
        let process_root = root.FindFirst(TreeScope_Descendants, &process_condition)?;
        let text_condition = automation.CreatePropertyCondition(
            windows::Win32::UI::Accessibility::UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TextControlTypeId.0),
        )?;
        let elements = process_root.FindAll(TreeScope_Descendants, &text_condition)?;
        let mut result = HashMap::new();

        for index in 0..elements.Length()? {
            let element = elements.GetElement(index)?;
            let text = element.CurrentName()?.to_string();
            let text = normalize_text(&text);
            if text.is_empty() {
                continue;
            }
            let automation_id = element.CurrentAutomationId()?.to_string();
            let class_name = element.CurrentClassName()?.to_string();
            let base_key = if automation_id.is_empty() {
                format!("{class_name}|{index}")
            } else {
                format!("{automation_id}|{class_name}")
            };
            let key = if result.contains_key(&base_key) {
                format!("{base_key}|{index}")
            } else {
                base_key
            };
            result.insert(key, text);
        }
        Ok(result)
    }
}

fn normalize_text(value: &str) -> String {
    value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_caption_text(value: &str) -> bool {
    let value = value.trim();
    value.chars().any(char::is_alphanumeric)
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "live captions" | "settings" | "help" | "minimize" | "maximize" | "close"
        )
        && !matches!(
            value,
            "实时字幕" | "设置" | "帮助" | "最小化" | "最大化" | "关闭"
        )
}

fn extract_delta(old: &str, new: &str) -> Option<String> {
    if old == new {
        return None;
    }
    if let Some(suffix) = new.strip_prefix(old) {
        return non_empty(suffix);
    }

    // Live Captions uses a rolling text window. Keep only the portion after the
    // largest overlap between the previous suffix and the current prefix.
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    let max_overlap = old_chars.len().min(new_chars.len());
    for overlap in (1..=max_overlap).rev() {
        if old_chars[old_chars.len() - overlap..] == new_chars[..overlap] {
            return non_empty(&new_chars[overlap..].iter().collect::<String>());
        }
    }

    // Corrections often replace punctuation or a few trailing characters.
    let common_prefix = old_chars
        .iter()
        .zip(&new_chars)
        .take_while(|(left, right)| left == right)
        .count();
    if common_prefix >= old_chars.len().min(4) {
        return non_empty(&new_chars[common_prefix..].iter().collect::<String>());
    }
    Some(new.trim().to_owned())
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn interruptible_pause(stop: &AtomicBool, total: Duration) {
    let interval = Duration::from_millis(50);
    let mut elapsed = Duration::ZERO;
    while elapsed < total && !stop.load(Ordering::Relaxed) {
        thread::sleep(interval.min(total - elapsed));
        elapsed += interval;
    }
}

#[cfg(test)]
mod tests {
    use super::{PunctuationSegmenter, extract_delta, normalize_text};

    #[test]
    fn extracts_appended_text() {
        assert_eq!(extract_delta("hello", "hello world"), Some("world".into()));
    }

    #[test]
    fn extracts_from_rolling_window() {
        assert_eq!(
            extract_delta("one two three", "two three four"),
            Some("four".into())
        );
    }

    #[test]
    fn ignores_unchanged_text() {
        assert_eq!(extract_delta("same", "same"), None);
    }

    #[test]
    fn normalizes_multiline_captions() {
        assert_eq!(normalize_text(" hello\r\n\r\nworld "), "hello world");
    }

    #[test]
    fn splits_chinese_caption_at_punctuation() {
        let mut segmenter = PunctuationSegmenter::default();
        assert_eq!(segmenter.push("你好，世界。下一句"), ["你好，", "世界。"]);
        assert_eq!(segmenter.finish(), Some("下一句".into()));
    }

    #[test]
    fn combines_updates_until_punctuation() {
        let mut segmenter = PunctuationSegmenter::default();
        assert!(segmenter.push("hello").is_empty());
        assert_eq!(segmenter.push("world!"), ["hello world!"]);
        assert_eq!(segmenter.finish(), None);
    }

    #[test]
    fn keeps_punctuation_runs_and_closing_quotes_together() {
        let mut segmenter = PunctuationSegmenter::default();
        assert_eq!(
            segmenter.push("真的吗？！下一句。"),
            ["真的吗？！", "下一句。"]
        );
    }

    #[test]
    fn flushes_when_buffer_reaches_capacity() {
        let mut segmenter = PunctuationSegmenter::with_capacity(5);
        assert_eq!(segmenter.push("一二三四"), Vec::<String>::new());
        assert_eq!(segmenter.push("五六"), ["一二三四五"]);
        assert_eq!(segmenter.finish(), Some("六".into()));
    }

    #[test]
    fn splits_large_updates_without_breaking_unicode_characters() {
        let mut segmenter = PunctuationSegmenter::with_capacity(3);
        assert_eq!(segmenter.push("甲乙丙丁戊己庚"), ["甲乙丙", "丁戊己"]);
        assert_eq!(segmenter.finish(), Some("庚".into()));
    }
}
