# Changelog

All notable changes to this project are documented in this file.

## [1.0.1] (本地修改版)

### Changed
- 默认字幕输出目录改为 `D:\livecap-saver\livecap-saver-log`，目录不存在时自动创建。

### Added
- 暂停/继续功能：运行中按 `p` 暂停、`r` 继续。暂停时程序保持运行但停止写入新字幕，
  继续后以最新字幕为基线恢复记录，不重复、不丢失暂停前已采集的内容。

## [1.0.0] - 2026-07-15

### Added

- Windows 11 Live Captions acquisition through Windows UI Automation.
- Plain-text and timestamped TXT output modes.
- Interactive output directory and format selection.
- Punctuation-aware line segmentation for Chinese and English captions.
- Configurable buffer limit with automatic flushing after 1024 characters by default.
- Graceful shutdown with Enter or Ctrl+C.
- Automated Windows release builds through GitHub Actions.

[1.0.0]: https://github.com/Booklight12/LivecapSaver/releases/tag/v1.0.0
