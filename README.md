# Windows 实时字幕保存器

一个 Windows 11 命令行工具，通过 Windows UI Automation 读取系统“实时字幕”，并持续保存为 TXT。

## 功能

- 在终端中选择输出目录和格式，也可使用命令行参数
- 可同时或单独输出无时间戳、带时间戳 TXT
- 在终端中实时显示采集状态与字幕
- 按中英文标点切分字幕，每个完整片段写入一行
- 无标点内容达到 1024 个字符时自动输出，避免缓冲区持续增长
- 自动等待实时字幕启动，停止时立即刷新并关闭输出文件

## 使用

1. 使用 `Win + Ctrl + L` 开启 Windows 实时字幕。
2. 运行 `cargo run --release`，默认输出到当前用户的 `Downloads` 目录，也可按终端提示修改。
3. 完成后按 Enter 或 Ctrl+C 停止采集。

也可以跳过交互提示直接指定参数：

```powershell
cargo run --release -- --output "D:\Captions" --format both
```

`--format` 支持 `both`、`plain` 和 `timestamped`。
缓冲区默认上限为 1024 个字符，可通过 `--buffer-size 2048` 调整。

输出文件以本次采集的启动时间命名。实时字幕和本工具应以相同权限级别运行；如果其中一个以管理员身份运行，另一个也需要如此。

## 构建

```powershell
cargo build --release
```

生成的程序位于 `target\release\livecap-saver.exe`。本项目仅支持 Windows 11。
