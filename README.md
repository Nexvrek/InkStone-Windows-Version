<div align="center">

<img src="app/InkStone.App/Assets/InkStoneLogo.png" width="112" alt="砚绘 InkStone 图标" />

# InkStone Windows Version

**砚绘 · 为 Windows 11 打造的原生数字绘画应用**<br />
38 波段光谱颜料混色 · Direct3D 12 绘画引擎 · WinUI 3 工作区

[![Release v1.1.0](https://img.shields.io/badge/Release-v1.1.0-2563eb?style=flat-square)](https://github.com/aaronderek/InkStone-Windows-Version/releases/tag/v1.1.0)
[![Windows 11 x64](https://img.shields.io/badge/Windows%2011-24H2%2B%20%C2%B7%20x64-111827?style=flat-square)](#下载与安装)
[![WinUI 3 and Direct3D 12](https://img.shields.io/badge/WinUI%203-Direct3D%2012-0078d4?style=flat-square)](#从源码构建与验证)
[![MIT License](https://img.shields.io/badge/License-MIT-10b981?style=flat-square)](LICENSE)

[下载安装](#下载与安装) · [界面预览](#界面预览) · [核心特性](#核心特性) · [快捷键](#常用快捷键) · [源码构建](#从源码构建与验证) · [macOS 版](https://github.com/aaronderek/InkStone-macOS-version)

<img src="docs/studio-dark.png" alt="砚绘 Windows 深色画室和笔刷试色" width="92%" />

</div>

---

## 下载与安装

**[下载 v1.1.0 Windows x64 安装包](https://github.com/aaronderek/InkStone-Windows-Version/releases/download/v1.1.0/InkStone-1.1.0-Windows-x64-Setup.exe)** · [SHA-256 校验文件](https://github.com/aaronderek/InkStone-Windows-Version/releases/download/v1.1.0/InkStone-1.1.0-Windows-x64-Setup.exe.sha256) · [发行说明](https://github.com/aaronderek/InkStone-Windows-Version/releases/tag/v1.1.0)

1. 双击 `InkStone-1.1.0-Windows-x64-Setup.exe`，按安装向导选择目录和桌面快捷方式。
2. 从「开始」菜单打开 **InkStone Windows Version**。更新时运行新版安装包即可。可在 Windows 的「已安装的应用」中卸载。

需要 **Windows 11 24H2 或更高版本、x64 处理器**，建议使用支持 **Direct3D 12 Feature Level 12_0** 的 GPU 和最新驱动。安装按当前用户完成，包含 .NET 和 Windows App SDK 运行时。作品库保存于 `%LOCALAPPDATA%\InkStone`，卸载会保留作品。

> [!NOTE]
> v1.1.0 安装包未进行 Authenticode 签名，Windows SmartScreen 可能会提示发布者未知。要核对下载文件，可在下载目录运行以下 PowerShell 命令。结果应与上方校验文件中的 SHA-256 一致，字母大小写不影响比对。
>
> ```powershell
> (Get-FileHash .\InkStone-1.1.0-Windows-x64-Setup.exe -Algorithm SHA256).Hash
> ```

## 界面预览

<table>
  <tr>
    <td width="50%" align="center"><img src="docs/studio-light.png" alt="浅色画室" /><br /><sub>浅色画室 · 色环与图层检查器</sub></td>
    <td width="50%" align="center"><img src="docs/studio-compact.png" alt="紧凑画室" /><br /><sub>紧凑布局 · 小窗口中的画布与涂抹选项</sub></td>
  </tr>
</table>

[HSB 数值面板](docs/color-picker.png) · [作品库与模板](docs/gallery-templates.png) · [关于页与版本信息](docs/about.png)

## 核心特性

### 光谱颜料、笔刷与柳叶铺色

在同一图层画一道黄，再用蓝色以中低不透明度横穿，交叠处会混成绿色。画笔、涂抹和柳叶笔共用「颜料混色」开关。开启时用 38 波段 Kubelka–Munk 模型估计颜料反射率，关闭时按 RGB 混合。用 **K** 切到柳叶笔沿轮廓铺色，用 **Shift + K** 切换擦除。

| 分类 | 出厂笔刷 |
| --- | --- |
| 厚涂 | 19 号笔刷、硬边圆、扁平刷、实感鬃毛、喷枪 |
| 素描 | 2H 结构铅笔、石墨铅笔、6B 石墨侧锋 |
| 质感 | 软炭条、干粉彩、干扫鬃毛 |

默认 **19 号笔刷（19 px）** 可用钝三角宽边铺面、用尖角切边。大小、流量和不透明度的压感可独立设置，并可把调好的参数存为新笔刷。Windows Ink 数位笔使用独立输入线程，保留压力、倾角和短笔划的历史采样。在右侧「笔迹优化」标签页可分别开启自适应平滑和 1–24 毫秒笔迹预测，两项默认关闭。精密触控板支持双指平移、捏合缩放，能提供双指角度的设备还可绕视口中心旋转画布。

### 图层、色彩与工作区

- **导入图片为图层**。从「文件 → 添加图片为图层」选择图片，或将文件拖到画布。每张图片单独成层，可撤销。大图会等比缩小并居中。
- **参考图窗口**。点击左侧放大镜下方的参考图按钮，或选择「视图 → 参考图窗口」。用左上角的文件夹导入图片，点击空心图钉可让窗口置顶，图钉会变为实心。触摸板双指捏合可缩放，放大后可双指平移。点右上角的 × 关闭窗口或退出应用后，下次打开都会恢复上次的图片。左上角的垃圾桶只清除参考图副本，原文件仍然保留。
- **笔刷库**。可批量导入 Photoshop 的 ABR、Clip Studio Paint 的 SUT 和 Procreate 的 BRUSH、BRUSHSET。导入器会将可识别的大小、形状和间距等属性映射到砚绘笔刷，纹理和自定义动态的效果可能与原作不同。自定义笔刷可以移动到多级文件夹。搜索支持笔刷名称和文件夹路径。大量笔刷按可见区域加载。
- **图层与蒙版**。使用图层组、剪切蒙版、透明像素锁定和 13 种混合模式。用黑白灰在图层蒙版上调整可见范围。
- **选区与变换**。支持套索、魔棒、羽化和自由变换。可移动、缩放、旋转或翻转选区内像素和活动图层。
- **检查器**。颜色、图层及笔刷面板可脱离侧栏成为浮窗。色彩面板提供色环、HSB、RGB、HSL 和 Lab。界面支持浅色、深色与 Windows 高对比度。
- **作品库**。支持模板与作品堆叠。可用密码和可选的 Windows Hello 在应用内锁定作品。磁盘上的画稿与缩略图仍以原格式存储。

画稿存在修改时，画室会在空闲时定期创建单独的恢复副本。发生显卡设备移除后，画室会重新创建设备并尝试载入最近的恢复副本。两次快照之间的修改可能需要重画。

### 画稿与导出

可打开 `.inkstone` v1–v3。无图层蒙版的画稿保存为 v2，含蒙版的画稿保存为 v3。可导出 PNG、JPEG、TIFF、WebP 或 BMP，前四种会附带文档的 ICC 配置。PSD 支持导入 8 位 RGB 或灰度的原始及 PackBits 图层。部分 PSD 可回退到内嵌合成图。Windows 版已测试 Swift v3 蒙版表示，仍待在真实 Mac 上复测完整的跨平台编辑往返。

## 常用快捷键

| 操作 | 快捷键 |
| --- | --- |
| 画笔、橡皮、涂抹、吸管、柳叶笔 | B、E、S、I、K |
| 柳叶笔铺色 / 擦除 | Shift + K |
| 套索、魔棒、移动、自由变换 | L、W、V、Ctrl + T |
| 临时取色、平移、旋转画布 | Alt、空格 + 拖动、R + 拖动 |
| 笔尖大小、不透明度 | [ / ]、数字 1–9 或 0 |
| 适合窗口、实际像素 | Ctrl + 0、Ctrl + 1 |
| 撤销、重做、保存 | Ctrl + Z、Ctrl + Shift + Z、Ctrl + S |
| 新建图层、复制图层、向下合并 | Ctrl + Shift + N、Ctrl + J、Ctrl + E |
| 检查器、笔刷库、笔刷设置 | Ctrl + Alt + I、Ctrl + Shift + B、Ctrl + Alt + B |
| 应用变换、取消 | Enter、Esc |

## 性能基准与引擎架构

以 RTX 5070 Ti Laptop GPU 和 3000 × 4000 画布测量模拟笔触、脏块合成和离屏 GPU 渲染，19 号笔刷的 **P50 为 0.32–0.35 ms**，**P95 为 0.75–0.85 ms**。计时截至 GPU 完成。完整样本、测试环境与 G-Sync 审核见[基准报告](docs/BENCHMARK.md)。

画稿采用 256 × 256 的稀疏瓦片，复制图层时可共享像素存储。落笔仅修改触及的瓦片，空闲画布停止提交帧。原生界面与 Rust 引擎的边界见[架构说明](docs/ARCHITECTURE.md)。

## 调试检测与诊断日志

遇到下笔卡顿、掉帧或界面无响应时，可在「帮助 → 调试检测」开启详细日志。日志逐条记录笔输入事件与排队延迟、每次帧调度、引擎调用的等锁与原生耗时、自动恢复副本的抓取过程，并带微秒级单调时间戳。文件写入 `%LOCALAPPDATA%\InkStone\logs`，单文件 32 MB 滚动、保留最近 5 个。各类别含义与排查步骤见[调试检测与诊断日志](docs/DIAGNOSTICS.md)。

## 从源码构建与验证

要构建与已发布安装包对应的版本，请使用 [v1.1.0 标签下的源码](https://github.com/aaronderek/InkStone-Windows-Version/tree/v1.1.0)。

需要 PowerShell 7、.NET SDK 10.0.301+、Rust 1.94+（`x86_64-pc-windows-msvc`）、Visual Studio C++ Build Tools 和 Windows 11 SDK 10.0.26100.0（含 `dxc.exe`）。构建安装包还需 Inno Setup 6，并将 `ISCC.exe` 加入 `PATH` 或传给 `-InnoCompiler`。

```powershell
pwsh -NoProfile -File .\scripts\build.ps1
& .\app\InkStone.App\bin\x64\Release\net10.0-windows10.0.26100.0\win-x64\InkStone.App.exe
pwsh -NoProfile -File .\scripts\test.ps1 -VerifyOnly
pwsh -NoProfile -File .\scripts\package.ps1
```

打包脚本将安装包和 SHA-256 文件写入 `dist\`。源代码中的 `app/` 是 WinUI 界面，`core/` 是 Rust 引擎和 HLSL 着色器，`installer/` 保存安装向导配置。

## 许可与署名

**© TigerMaxxin 2026** · 本项目采用 [MIT License](LICENSE)。

光谱颜料着色器基于 [Ronald van Wijnen 的 Spectral.js 3.0.0](https://github.com/rvanwijnen/spectral.js/tree/3.0.0)。Windows 版还使用 CommunityToolkit.Mvvm、WinUI / Windows App SDK、.NET 和 windows-rs，以及提供编解码与色彩管理的 Rust 库。完整许可与署名随安装包分发，也可在应用中通过「帮助 → 关于砚绘 InkStone」打开。[第三方许可与署名](THIRD-PARTY-NOTICES.txt)
