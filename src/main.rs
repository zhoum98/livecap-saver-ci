mod capture;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use capture::{CaptureConfig, CaptureEvent};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("错误：{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let Some(config) = parse_config()? else {
        print_help();
        return Ok(());
    };

    std::fs::create_dir_all(&config.output_dir)
        .map_err(|error| format!("无法使用输出目录 {}：{error}", config.output_dir.display()))?;

    println!("输出目录：{}", config.output_dir.display());
    println!("正在启动采集，请先按 Win + Ctrl + L 开启 Windows 实时字幕。");
    println!("采集过程中按 Enter 或 Ctrl+C 停止。\n");

    let stop = Arc::new(AtomicBool::new(false));
    let signal_stop = Arc::clone(&stop);
    ctrlc::set_handler(move || signal_stop.store(true, Ordering::Relaxed))
        .map_err(|error| format!("无法注册 Ctrl+C 处理程序：{error}"))?;

    let input_stop = Arc::clone(&stop);
    thread::spawn(move || {
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        input_stop.store(true, Ordering::Relaxed);
    });

    let (sender, receiver) = mpsc::channel();
    let worker_stop = Arc::clone(&stop);
    thread::spawn(move || capture::run(config, worker_stop, sender));

    loop {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(CaptureEvent::Started(paths)) => {
                for path in paths {
                    println!("写入文件：{}", path.display());
                }
            }
            Ok(CaptureEvent::Status(status)) => eprintln!("状态：{status}"),
            Ok(CaptureEvent::Caption { timestamp, text }) => {
                println!("[{timestamp}] {text}");
            }
            Ok(CaptureEvent::Stopped(result)) => {
                result?;
                println!("\n采集已停止，文件已保存。");
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("采集线程意外退出".into());
            }
        }
    }
}

fn parse_config() -> Result<Option<CaptureConfig>, String> {
    let mut args = std::env::args_os().skip(1);
    let mut output_dir = None;
    let mut format = None;
    let mut buffer_size = 1024;

    while let Some(argument) = args.next() {
        match argument.to_string_lossy().as_ref() {
            "-h" | "--help" => return Ok(None),
            "-o" | "--output" => {
                output_dir = Some(PathBuf::from(args.next().ok_or("--output 后需要提供目录")?));
            }
            "-f" | "--format" => {
                format = Some(
                    args.next()
                        .ok_or("--format 后需要提供 both、plain 或 timestamped")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--buffer-size" => {
                let value = args
                    .next()
                    .ok_or("--buffer-size 后需要提供字符数")?
                    .to_string_lossy()
                    .into_owned();
                buffer_size = value
                    .parse::<usize>()
                    .map_err(|_| "--buffer-size 必须是正整数")?;
                if buffer_size == 0 {
                    return Err("--buffer-size 必须大于 0".into());
                }
            }
            value if value.starts_with('-') => return Err(format!("未知参数：{value}")),
            _ if output_dir.is_none() => output_dir = Some(PathBuf::from(argument)),
            value => return Err(format!("多余参数：{value}")),
        }
    }

    let output_dir = match output_dir {
        Some(path) => path,
        None => prompt_output_dir()?,
    };
    let format = match format {
        Some(format) => format,
        None => prompt_format()?,
    };
    let (save_plain, save_timestamped) = match format.to_ascii_lowercase().as_str() {
        "both" | "1" => (true, true),
        "plain" | "2" => (true, false),
        "timestamped" | "3" => (false, true),
        _ => return Err("输出格式必须是 both、plain 或 timestamped".into()),
    };

    Ok(Some(CaptureConfig {
        output_dir,
        save_plain,
        save_timestamped,
        buffer_size,
    }))
}

fn prompt_output_dir() -> Result<PathBuf, String> {
    let default = default_output_dir();
    print!("输出目录 [{}]：", default.display());
    io::stdout().flush().map_err(|error| error.to_string())?;
    let input = read_line()?;
    Ok(if input.is_empty() {
        default
    } else {
        PathBuf::from(input.trim_matches('"'))
    })
}

fn prompt_format() -> Result<String, String> {
    println!("输出格式：1) 两种格式  2) 无时间戳  3) 带时间戳");
    print!("请选择 [1]：");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let input = read_line()?;
    Ok(if input.is_empty() { "1".into() } else { input })
}

fn read_line() -> Result<String, String> {
    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|error| format!("读取输入失败：{error}"))?;
    Ok(input.trim().to_owned())
}

fn default_output_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .map(|path| path.join("Downloads"))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn print_help() {
    println!(
        "Windows 实时字幕保存器\n\n\
         用法：\n  livecap-saver [输出目录] [选项]\n\n\
         选项：\n  -o, --output <目录>       TXT 输出目录\n  \
         -f, --format <格式>      both、plain 或 timestamped\n  \
         --buffer-size <字符数>   无标点时的缓冲上限，默认 1024\n  \
         -h, --help               显示帮助\n\n\
         不提供参数时，程序会交互式询问输出目录和格式。"
    );
}
