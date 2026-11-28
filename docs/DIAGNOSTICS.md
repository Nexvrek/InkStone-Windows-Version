# 调试检测与诊断日志

砚绘内置一个默认关闭的详细日志记录器，用于排查下笔卡顿、掉帧、界面无响应和设备丢失。

## 开启方式

打开「帮助 → 调试检测」，把「详细日志」开关打开。开关状态会保存在
`%LOCALAPPDATA%\InkStone\diagnostics.json`，下次启动会自动继续记录；排查结束后请在同一个对话框关闭。

对话框里可以查看当前日志路径、已写入行数、文件大小，也可以直接打开日志文件夹或清空日志。

## 日志位置

```text
%LOCALAPPDATA%\InkStone\logs\inkstone-debug-YYYYMMDD-HHMMSS.log
```

单个文件达到 32 MB 后自动滚动，最多保留最近 5 个文件。日志只写在本机，不会上传。

## 行格式

```text
HH:mm:ss.fff T+00012.345678 [T15] [engine] >> push_samples n=8
HH:mm:ss.fff T+00012.347901 [T15] [engine] << push_samples n=8 等锁=0.014ms native=0.912ms status=Ok
```

- `HH:mm:ss.fff` — 墙钟时间，毫秒
- `T+…` — 从开启日志起的单调时间，微秒精度（不受系统改时间影响）
- `[T15]` — 托管线程 ID
- `[engine]` — 类别

## 类别

| 类别 | 内容 |
| --- | --- |
| `lifecycle` | 日志开启/关闭、文件滚动 |
| `env` | 应用版本、系统、CPU、GPU、日志路径 |
| `pen.thread` | 独立笔输入线程收到的原始事件、`inputLag`（硬件事件到线程的延迟） |
| `pen.ui` | 事件进入 UI 线程时的 `queueDelay`、被丢弃的事件及原因 |
| `input` | 按键/移动/抬起处理、坐标、压力、每个处理函数的总耗时 |
| `frame` | 每次 `CompositionTarget.Rendering`：与上一帧的间隔、本帧耗时、`dirty`/`presented`/`retry` |
| `present` | 面板挂接、尺寸/DPI 变化、`SubmitViewport` 耗时 |
| `engine` | 原生调用的`等锁`与`native`耗时，`>>` / `<<` 成对出现 |
| `stroke` | 一次推送的采样数、时间范围、`push` 耗时 |
| `recovery` | 每 30 秒自动恢复副本的抓取/写入耗时、跳过原因 |
| `model` | 工具、笔刷、图层、选区等状态变化，`SyncFromEngine` 耗时 |
| `ui` | UI 线程心跳 |
| `watchdog` | UI 线程或整个进程的停顿，以及恢复时长 |
| `runtime` | 每秒一次的 GC 次数、暂停时间、堆大小、线程池、CPU 时间 |
| `fatal` | 未处理异常及内部异常堆栈 |

## 排查下笔卡顿

1. 搜 `[watchdog]`：出现「UI 线程 N ms 未响应」说明 UI 线程被阻塞，后面的「恢复，阻塞约 N ms」给出总时长；出现「进程整体停顿」说明整个进程（含后台线程）被挂起，通常是 GPU 驱动复位或系统冻结。
2. 搜 `>>`：`engine`、`model`、`recovery` 的调用都是成对记录。最后一条只有 `>>` 没有 `<<` 的调用，就是卡住的位置。
3. 看 `[input]` 的 `delay=` 和 `HandlePointerMoved 完成`：前者是事件排队到进入 UI 线程的时间，后者是 UI 线程本身处理一个事件花的时间。
4. 看 `[engine]` 的 `等锁=`：恢复副本每 30 秒抓取一次，会短暂持有会话锁；如果卡顿周期性地出现在 30 秒边界，这一项会明显变大。
5. 看 `[recovery]` 的 `capture 等锁` 与 `write_recovery` 耗时，确认自动保存是否是触发点。
6. 看 `[runtime]` 的 `pause=`（GC 累计暂停）与 `threadpool=`，排除 GC 或线程池饥饿。

建议让出现问题的用户开启日志后重现一次卡顿，关闭日志，再把 `logs` 目录下最新的文件发回来。
