# 开发与贡献指南

[English](CONTRIBUTING.md) | 简体中文

感谢你参与构建 Pinnace Host。欢迎使用中文或英文提交 Issue 与 Pull Request。

## 反馈问题与安全漏洞

提交 [Issue](https://github.com/hiouttime/PinnaceHost/issues) 时请附上：
- 服务端系统版本以及客户端设备与应用版本；
- 连接方式（同一局域网、iCloud、Tailscale / Headscale 或 Cloudflare）；
- 操作步骤、预期表现与实际发生的情况；
- 服务端日志（macOS 可在「控制台」中按进程 `PinnaceHost` 过滤；摄像头问题请同时查看 `.pinnace.host.camera`）。日志中可能包含设备名和网络地址，公开发布前请先检查。

**安全问题** —— 任何可能绕过用户授权完成连接、配对或解锁屏幕的漏洞，请勿在公开 Issue 中报告，请通过 [GitHub Security Advisories](https://github.com/hiouttime/PinnaceHost/security/advisories/new) 私密提交。

---

## 架构与目录结构

### 模块依赖图

```text
Protocol/v1.md (+ vectors/v1.json)
  │
  ▼
Core/ (pinnace-core — #![forbid(unsafe_code)])
  │   帧协议 · P-256 设备身份 · TLS 1.3 / QUIC (X25519MLKEM768) · ICE · PathGroup
  │   用户态 Tailscale/Headscale · 跨系统远端路径解析
  ▼
Core/protocol/ (pinnace-protocol)
  │   确定性 CBOR 编解码器 · SPAKE2 配对 · 码率控制 · NAT 探测 · Cloudflare D1/TURN
  ▼
Core/host/ (pinnace-host-common)
  │   所有主机共用的连接、配对与会话 · 信任 · 隐私遮罩规则 · Opus 音频
  │   跨平台 AgentHub 与官方编程智能体适配器 (agents/)
  ├──► Windows/   Rust + Slint 托盘/引导界面 + SudoVDA 虚拟显示器驱动与 usbip-win2 虚拟 USB 控制器驱动
  ├──► Android/   Rust 主机守护进程 + Jetpack Compose APK/输入法 + app_process Java 平台服务
  ▼
Core/ffi/ (pinnace-ffi — UniFFI 绑定)
  └──► Apple/     PinnaceCore (xcframework + Swift 绑定) 与 PinnaceProtocol (+ PinnaceCloudflare)
         └──► Mac/   PinnaceHost 菜单栏应用 · PinnaceHostKit · PinnaceCamera · PinnaceMic
```

### 目录结构

```text
Protocol/                     权威线上协议 v1 规范（v1.md）与基准测试向量（vectors/v1.json）
Core/                         pinnace-core 纯安全 Rust 传输层、Tailnet、ICE/QUIC 与路径解析工具
  protocol/                   pinnace-protocol：CBOR 编解码器、SPAKE2 配对、码率控制、NAT 与 Cloudflare
  host/                       pinnace-host-common：共享会话驱动、信任、音频、远程接入与跨平台 AgentHub
  ffi/                        pinnace-ffi：面向 Swift 与 Kotlin 的 UniFFI 绑定（build-apple.sh 构建 Apple 框架）
  bindgen/                    独立的 uniffi-bindgen 绑定生成工具 crate
Apple/                        共享 Swift 包
  PinnaceCore/                封装 pinnace-ffi 的生成 Swift 包与 xcframework
  PinnaceProtocol/            Swift 协议封装、配对调度、iCloud 账号（设备列表与信令）与 PinnaceCloudflare
Mac/                          macOS 服务端
  PinnaceHost.xcodeproj       通用二进制 macOS 菜单栏应用工程（Apple 芯片 + Intel）
  PinnaceHost/                应用生命周期、MacSession、异地连接、设备信任、设置向导与菜单栏界面
  PinnaceHostKit/             虚拟显示器、ScreenCaptureKit HEVC/AAC-ELD 采集、输入、菜单栏、Touch Bar、
                              Xcode 模拟器直传（Portholes/Simulators/ + SimulatorBridge/）与 macOS 智能体平台钩子
  PinnaceCamera/              Core Media I/O 摄像头系统扩展
  PinnaceMic/                 CoreAudio 虚拟麦克风插件（含免安装独立测试工具 Harness/）
  Config/  scripts/           构建配置与 entitlements；install.sh、package.sh、check-mic-driver.sh、
                              forget-displays.swift、check-localization.py
Windows/                      Windows 服务端（Rust + Slint 界面）、SudoVDA 与 usbip-win2 驱动、
                              虚拟摄像头的媒体源 camera/、网络测试探针 probe/
Android/                      Android 服务端 Gradle 工程：app/（Compose + 输入法）、core/（Rust）、platform/（app_process）
```

仓库内依赖严格单向：`Windows/` 与 `Android/` 构建在 `Core/`、`Core/protocol/` 与 `Core/host/` 之上；Apple 端由 `PinnaceHost` 引用 `PinnaceHostKit` 与 `PinnaceProtocol`，而 `PinnaceProtocol` 仅依赖 `PinnaceCore` 与 Apple 系统框架。

---

## 从源码构建

### macOS

需要 **Xcode 27.2+**（Swift 6.2）及通过 [rustup](https://rustup.rs) 安装的 **Rust stable**：

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
git clone https://github.com/hiouttime/PinnaceHost.git
cd PinnaceHost
Mac/scripts/install.sh
```

- `Mac/scripts/install.sh` 会编译 Rust 核心与 macOS 主程序，以一致签名原地替换安装到 `/Applications/PinnaceHost.app`（已授予的 macOS 权限无需重新授权）并启动。
- 若直接用 Xcode 打开 `Mac/PinnaceHost.xcodeproj`，请先运行一次 `Core/ffi/build-apple.sh`（每次修改 `Core/` 后也需重新运行）以生成 `Apple/PinnaceCore`。若 `xcode-select` 指向 Command Line Tools，直接执行 `xcodebuild` 或 `swift` 命令前需加上 `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`（脚本内已自动处理）。
- `Mac/scripts/package.sh` 在 `Mac/.build/` 下构建经 Developer ID 签名并公证的通用 DMG。

**本地签名配置（`Mac/Config/Local.xcconfig`，已 gitignore）：**

将你自己的签名团队写入 `Mac/Config/Local.xcconfig`——请勿提交个人的 Team ID、包名前缀或 OAuth Client ID：

```xcconfig
DEVELOPMENT_TEAM = ABCDE12345
PINNACE_BUNDLE_ID_PREFIX = com.yourname
PINNACE_HOST_ENTITLEMENTS = $(SRCROOT)/Config/Local.entitlements
PINNACE_CLOUDFLARE_CLIENT_ID = your_oauth_client_id
```

- 在 entitlements 中加入 `com.apple.developer.system-extension.install` 可安装调试 `PinnaceCamera` 摄像头扩展（需付费 Apple Developer 团队，且应用必须从 `/Applications` 启动；macOS 仅在 `CURRENT_PROJECT_VERSION` 递增时升级已安装的系统扩展，`install.sh` 会自动递增版本号）。可通过 `systemextensionsctl list` 查看扩展状态。
- 配置带 CloudKit 的 iCloud 容器（`com.apple.developer.icloud-container-identifiers` 与 `com.apple.developer.icloud-services`）可开启同账号免码互信；再配上键值存储（`com.apple.developer.ubiquity-kvstore-identifier`，取值与客户端相同），即可开启 iCloud P2P 信令。
- `PINNACE_CLOUDFLARE_CLIENT_ID` 用于开启 Cloudflare OAuth 登录（内置 Tailscale / Headscale 登录无需额外参数）。

### Windows

在装有 Rust stable 的 Windows 10 或 11 上运行，另需 [NASM](https://www.nasm.us)，放在 `PATH` 里或由 `$env:NASM` 指定：

```powershell
winget install NASM.NASM   # 再把它的目录加入 PATH：C:\Program Files\NASM
cd Windows
cargo build --release
```

NASM 用来编译 OpenH264 的汇编。显卡没有编码器的电脑靠 OpenH264 编码，没有汇编时每帧要多花一到两倍时间，所以 x86-64 缺 NASM 时编译会直接失败。装好 NASM 后，OpenH264 不会自己重新编译：如果编译因缺 NASM 停下，或最后在链接时找不到符号 `WelsCPUIdVerify`，请运行 `cargo clean --release -p openh264-sys2` 再编译。

主机只由它的系统服务运行，虚拟显示器、锁屏和 UAC 确认框都离不开它。直接打开程序时，已安装则显示已安装主机的面板，未安装则只显示安装向导；`target\release\pinnace-host.exe --install`（需要管理员）可以不经向导直接安装编译出的程序。仅供测试：用 `--features probe` 编译的版本还能在控制台里以当前用户运行主机：`pinnace-host --console [--port N] [--pair] [--data-dir DIR] [--test-password PASSWORD]`，供 `probe/` 配对。

在编译或运行环境变量中设置 `PINNACE_CLOUDFLARE_CLIENT_ID` 可开启 Cloudflare 登录。虚拟显示器依赖 `Windows/drivers/sudovda/` 下的 SudoVDA 驱动；未安装该驱动时直接采集物理显示器。设备的麦克风是一个模拟的 USB 麦克风，接在 `Windows/drivers/usbip/` 的虚拟 USB 控制器上；没有它，主机就不提供麦克风。`--install-drivers` 会安装这两个驱动（需要管理员）。在 Windows 11 上，设备的摄像头是一个虚拟摄像头，不需要驱动：画面来自 `Windows/camera/` 里的库，编译时放进主机程序，由 `--install` 注册；没有它，主机就不提供摄像头。

本地试改动时可用 `cargo build --profile quick`：运行一样快，重新编译快得多；给别人下载的包用 `--release`（见 `.cargo/config.toml`）。

### Android

需要 Android SDK、NDK `30.0.16248370`、`cargo-ndk`、JDK 21 以及 `rustup target add aarch64-linux-android`：

```sh
cd Android
./gradlew :app:assembleDebug
scripts/run.sh --pair
```

服务端无需 root，以 `shell` 用户运行：可在手机端通过系统「无线调试」或 Shizuku 启动，也可在电脑上通过 ADB 运行 `scripts/run.sh` 启动。编译时设置环境变量 `PINNACE_CLOUDFLARE_CLIENT_ID` 即可启用 Cloudflare 登录。

---

## 线上协议与测试

### 协议变更

[`Protocol/v1.md`](Protocol/v1.md) 是唯一权威规范：当代码实现与规范不一致时，以规范为准。除视频包中的 NAL 单元由两端原地解析以避免拷贝外（规范第 7 节），全部消息与载荷均由 `Core/protocol/src/codec` 中的确定性 CBOR 编解码器统一处理。Rust 核心内部说明见 [`Core/README.md`](Core/README.md)。

任何线上协议格式改动必须在同一个 Pull Request 中同步更新：
1. `Protocol/v1.md`；
2. `Core/protocol/src/codec`（及 `Core/src/wire.rs`）并重新生成 Swift/Kotlin UniFFI 绑定；
3. `Core/ffi/tests/vectors.rs` 中的示例，并重新生成 `Protocol/vectors/v1.json`：
   ```sh
   (cd Core && PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write)
   ```
4. `Apple/PinnaceProtocol` 封装及各平台服务端消费逻辑。

### 运行测试

```sh
(cd Core && cargo test)                          # Rust 传输层、Tailnet、编解码器、准入状态机与 AgentHub
(cd Apple/PinnaceCore && swift test)             # 生成的 UniFFI Swift 绑定测试
(cd Apple/PinnaceProtocol && swift test)         # Swift 协议封装与 Cloudflare 客户端测试
(cd Mac/PinnaceHostKit && swift test)            # macOS 显示、输入、窗口与智能体集成测试
Mac/scripts/check-mic-driver.sh                  # 免安装、不重启 coreaudiod 测试 PinnaceMic 音频插件
python3 Mac/scripts/check-localization.py        # 检查全部 6 种语言的 String Catalog 与 Swift 代码引用
```

涉及画面串流、输入注入或窗口行为的改动，请同时用真实客户端设备实测验证。

---

## 代码规范与 macOS 私有系统接口

### 文案与多语言

服务端跟随系统语言（英文为源语言与回落语言），完整支持六种语言：`en`、`zh-Hans`、`zh-Hant`、`ja`、`ru`、`tr`。

- 界面文本统一放在 String Catalog（`Mac/PinnaceHost/Localization/<Table>.xcstrings` 或包内 `Sources/<Target>/Resources/`），使用手动 `lowerCamelCase` 键名与命名占位符（`%1$(name)@`），在代码中通过生成的符号引用（`Text(.Panel.remoteAccess)`）。
- 服务端不替客户端拼装界面报错文案：线上只发送类型化枚举（如 `Failure`、`ThreadState`），由客户端按本机语言展示；主机自身内容（应用/窗口/菜单名、智能体输出、系统错误详情）按原样透传。
- 日志统一使用英文。提交涉及文案的改动前请运行 `python3 Mac/scripts/check-localization.py`。

### 代码风格

- 与周围代码保持一致：Swift 6 严格并发、2 空格缩进、单行不超过约 120 列；`pinnace-core` 禁止 `unsafe` 代码。
- 文档注释说明类型或函数的用途与非直觉约束，不复述代码字面逻辑。
- 不添加任何统计埋点、遥测或自建中心服务：Pinnace Host 只与用户自己的设备和用户本人的云账号通信。
- 较大改动请先开 Issue 对齐设计，每个 Pull Request 聚焦单一主题。

### macOS 私有系统接口

macOS 端依赖以下未公开系统接口（集中声明在 `Mac/PinnaceHostKit/Sources/CGVirtualDisplay`、`SimulatorBridge` 与 `Mac/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift` 中），因此不支持沙盒化，也无法上架 Mac App Store。增删私有调用时请同步维护此列表：

- `CGVirtualDisplay`（CoreGraphics）— 按会话创建虚拟 Retina 显示器。所有虚拟显示器固定复用四个序列号，防止 ColorSync 持续堆积色彩配置导致应用卡顿（`sudo swift Mac/scripts/forget-displays.swift` 可清理其他虚拟显示器工具遗留的配置）。
- `SkyLight` — 窗口事件通知、窗口属性查询、屏幕外窗口缩略图截取，以及通过 `CGSCurrentCursorSeed` / `CGSSetConnectionProperty` 读取硬件光标形状。
- `CoreDock`（`CoreDockSetAutoHideEnabled` 等）— 会话期间保持程序坞状态。
- `_AXUIElementGetWindow` — 将辅助功能元素映射为 `CGWindowID`。
- `TCC`（`TCCAccessPreflight`、`TCCAccessRequest`）— 查询与请求系统音频录制权限。
- `DFRFoundation`（`DFRTouchBarSimulatorCreate`）— 在无实体 Touch Bar 的 Mac 上驱动应用生成 Touch Bar 内容。
- `CoreSimulator`（`SimulatorBridge`）— 无窗口采集 Xcode 模拟器画面并直接注入触控与硬件按钮操作。
- `login`（`SACLockScreenImmediate`）— 会话结束时干净地重新锁定屏幕。

## 许可证

提交贡献即表示你同意所提交的代码按本项目相同的 [Apache License 2.0](LICENSE) 协议授权。
