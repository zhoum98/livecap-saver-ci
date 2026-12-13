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
    println!("采集过程中：输入 p 暂停，输入 r 继续，按 Enter 或 Ctrl+C 停止。\n");

    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let signal_stop = Arc::clone(&stop);
    ctrlc::set_handler(move || signal_stop.store(true, Ordering::Relaxed))
        .map_err(|error| format!("无法注册 Ctrl+C 处理程序：{error}"))?;

    // 键盘命令线程：p 暂停、r 继续、Enter/Ctrl+C 停止。
    // Ctrl+C 由上面的 handler 处理；这里读取标准输入的每一行命令。
    let input_stop = Arc::clone(&stop);
    let input_paused = Arc::clone(&paused);
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) => {
                    // 标准输入关闭（如重定向场景），视为停止信号
                    input_stop.store(true, Ordering::Relaxed);
                    break;
                }
                Ok(_) => {
                    let command = line.trim().to_ascii_lowercase();
                    match command.as_str() {
                        "" | "q" | "quit" | "exit" => {
                            input_stop.store(true, Ordering::Relaxed);
                            break;
                        }
                        "p" | "pause" | "暂停" => {
                            input_paused.store(true, Ordering::Relaxed);
                        }
                        "r" | "resume" | "继续" => {
                            input_paused.store(false, Ordering::Relaxed);
                        }
                        _ => {
                            println!("未知命令：{}（p 暂停 / r 继续 / Enter 停止）", line.trim());
                        }
                    }
                }
                Err(_) => {
                    input_stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    });

    let (sender, receiver) = mpsc::channel();
    let worker_stop = Arc::clone(&stop);
    let worker_paused = Arc::clone(&paused);
    thread::spawn(move || capture::run(config, worker_stop, worker_paused, sender));

    loop {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(CaptureEvent::Started(paths)) => {
                for path in paths {
                    println!("写入文件：{}", path.display());
                }
            }
            Ok(CaptureEvent::Status(status)) => println!("状态：{status}"),
            Ok(CaptureEvent::Paused) => println!("已暂停：继续运行但停止写入新字幕，输入 r 恢复记录。"),
            Ok(CaptureEvent::Resumed) => println!("已继续：以最新字幕为基线，恢复记录。"),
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

/// 默认输出目录：固定为 D:\livecap-saver\livecap-saver-log。
/// 目录不存在时由 run() 中的 create_dir_all 自动创建，确保字幕写入该路径。
fn default_output_dir() -> PathBuf {
    PathBuf::from(r"D:\livecap-saver\livecap-saver-log")
}

fn print_help() {
    println!(
        "Windows 实时字幕保存器\n\n\
         用法：\n  livecap-saver [输出目录] [选项]\n\n\
         选项：\n  -o, --output <目录>       TXT 输出目录，默认 D:\\livecap-saver\\livecap-saver-log\n  \
         -f, --format <格式>      both、plain 或 timestamped\n  \
         --buffer-size <字符数>   无标点时的缓冲上限，默认 1024\n  \
         -h, --help               显示帮助\n\n\
         运行中命令：p / pause 暂停，r / resume 继续，Enter 或 Ctrl+C 停止。\n\
         不提供参数时，程序会交互式询问输出目录和格式。"
    );
}
