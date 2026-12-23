<div align="center">

<img src=".github/icon.png" width="128" height="128" alt="Pinnace Host 图标">

# Pinnace Host

**[Pinnace](https://pinnace.app) 背后的远程桌面服务端，支持 Mac、Windows 与 Android。**

[English](README.md) | 简体中文

[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-black?logo=apple)
![Apple silicon | Intel](https://img.shields.io/badge/Mac-Apple%20silicon%20%7C%20Intel-555)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust)

</div>

Pinnace Host 是 [Pinnace App](https://pinnace.app) 的桌面服务端，可运行在 Mac、Windows 与 Android 上。Mac 版功能最完整，也是目前唯一发布了正式构建的一端，见[平台](#平台)。

Pinnace 是一款为触控重塑的远程桌面软件，从手机、平板到折叠屏，精心打磨的交互与界面让你在移动设备上操作电脑依然从容顺手。

我们开源了 Pinnace Host 服务端及底层通信协议，希望让你用得安心：我们没有、也绝不会截取或收集你的屏幕画面与任何操作。你可以尽情审计每一行代码，也欢迎一起添砖加瓦。

## 平台

目前只有 Mac 版发布了构建。Windows 与 Android 版暂时需要从源码构建。

| | Mac | Windows | Android |
| --- | --- | --- | --- |
| 状态 | [已发布](https://github.com/hiouttime/PinnaceHost/releases) | 从源码构建，尚未发布 | 从源码构建，尚未发布；还没有在真机上测试 |
| 系统要求 | macOS 15 或更高版本 | Windows 10 或 11 | Android 14 或更高版本，无需 root |
| 画面 | HEVC；Apple 芯片支持 HDR 与 4:4:4 全色度 | GPU 上的 H.264 或 HEVC；软件编码回退为 H.264 | H.264 或 HEVC |
| 声音 | ✓ | ✓（Opus） | ✓ |
| 文本输入 | ✓ | ✓ | ✓ |
| 剪贴板（文本） | ✓ | ✓ | ✓ |
| 启动器 | ✓ | ✓ | ✓ |
| 菜单栏 | ✓ | ✓ | — |
| 隐私遮罩 | ✓ | ✓ | ✓ |
| 解锁 | ✓ | ✓（可用时） | ✓ |
| 麦克风 | ✓ | ✓（装有回环设备时） | — |
| 摄像头、文件、Touch Bar、编程助手 | ✓ | — | — |
| 远程接入 | iCloud、Tailscale / Headscale、Cloudflare | Cloudflare、Tailscale | 暂未支持 |

## Mac 上的功能

- **1:1 视网膜专属显示器。** Mac 端按你当前设备视口的尺寸和比例独立创建虚拟显示器，以低延迟 HEVC 推流（Apple 芯片支持 HDR 与 4:4:4 全色度）：文字不用双指缩放也清晰锐利，终端按手持屏幕宽度自动折行，桌上的物理显示器排列纹丝不动。切入画中画小窗时无需重配采集器即可平滑降至 1 fps 并保持声音不断。
- **窗口、全屏与扩展。** 窗口模式在菜单栏下方显示画面；全屏模式显示整个 Mac 桌面，并遮住 Mac 自己的显示器；扩展模式显示同一桌面，但保留 Mac 的显示器可见。
- **侧边快捷栏与修饰键。** ⌘C、⌘V 一点即用，还有完整的 ⌃ ⌥ ⌘ 修饰键栏，按快捷键或在终端里发送 ⌃C 都很顺手。
- **剪贴板。** 在 Mac 上复制的文本会送到设备，设备上复制的文本也会写入 Mac，每个方向最多 128 KiB。
- **原生菜单、程序坞菜单与 Touch Bar。** 前台 app 的完整菜单栏、程序坞图标右键菜单与 Touch Bar（含按钮、连续滑块和网页标签缩略图）直接转化为原生触控控件。
- **原生输入、焦点跟随与语音听写。** 直接调用移动设备自带键盘、自动纠错、语音听写和输入法（中文、日本語混输无候选框冲突）；Mac 上点进输入框时键盘自动跟随弹出，文字直达当前光标。
- **指针由设备绘制。** 画面中不含指针，设备在指针所在的位置按 Mac 上的指针形状绘制。
- **窗口与程序坞总览抽屉。** 所有打开窗口的实时缩略图与程序坞并列展示；点一下，目标窗口即刻铺满屏幕。
- **免推流直连编程助手。** 无需开启桌面视频流，也能通过轻量加密连接直接浏览和驱动 Mac 上的 **Codex** 与 **Claude Code** 会话：查看代码改动与终端输出、发送指令、回答提问并远程批准工具调用。
- **系统声音同步。** Mac 本机的声音实时传到你的设备上播放，同时自动静音 Mac 本地扬声器。
- **接收设备发来的文件。** 从设备发送来的文件保存在 Mac 的「下载」文件夹中，重名时自动加序号。
- **设备当麦克风。** 可选的「Pinnace Microphone」驱动从设置窗口安装，需要输入管理员密码；安装时系统会重启 Core Audio，Mac 的声音会中断片刻。设备只在 Mac 上有应用正在录音时才录音。
- **远程解锁与系统认证弹窗填充。** 不仅能解锁锁屏的 Mac，遇到 macOS 的 Touch ID / 管理员密码弹窗（包括 Safari 与「密码」应用的解锁提示）时，也能在手机上直接用面容 ID 确认并自动填入。主动离开会话会先归还窗口再立即锁屏；网络意外闪断则会保持黑屏等待一分钟以便无感重连。
- **桌面隐私屏。** 远程连接期间，Mac 的物理显示器自动切换为全黑隐私屏，桌前旁人看不到你的会话内容。
- **iPhone 当摄像头。** 可选的「Pinnace Camera」系统扩展让 Mac 上的 FaceTime、Zoom 等所有视频软件都能直接调用 iPhone 的多焦段摄像头。
- **随处连接。** 同一局域网下设备自动发现 Mac；出门在外时，可通过同一 iCloud 账号自动 P2P 打洞直连、通过内置用户态 **Tailscale / Headscale** 节点组网（无需安装系统 VPN，支持官方或自定义 DERP 中继），或使用你自己 **Cloudflare** 账号里的信箱与 TURN 中继兜底。
- **签名校验的闲时与远程更新。** 闲置时自动检查 GitHub Releases 并校验 Apple 开发者签名一致性后原地更新；两端协议版本不一致时，已受信任的移动设备还可一键触发 Mac 端远程升级。

## 安装（Mac）

1. 从 [Releases](https://github.com/hiouttime/PinnaceHost/releases) 下载 `PinnaceHost-<版本>.dmg`，打开后把
   Pinnace Host 拖入「应用程序」。
2. 打开 Pinnace Host，按设置向导完成三步配置（见[快速开始](#快速开始)）。

需要运行 macOS 15 或更高版本的 Mac，Apple 芯片和 Intel 均可。Intel Mac 仅传输 SDR 4:2:0 画面（不含 HDR 与 4:4:4 全色度）。

发布分为两个通道：`vX.Y.Z` 是正式版，`vX.Y.Z-beta.N` 是测试版（在 Releases 页面标为 pre-release）。每个版本只在自己的通道内自动更新：测试版只更新到更新的测试版，正式版只更新到更新的正式版。没有切换开关，要换通道请手动安装另一通道的 DMG。

## 快速开始

第一次在 Mac 上打开 Pinnace Host 时，设置窗口会引导完成三步：

1. **授予权限。**
   - **辅助功能**：用于点击、滚动和输入，追踪文本焦点，读取菜单栏、程序坞菜单与 Touch Bar，摆放窗口及响应系统认证弹窗。
   - **屏幕录制**：用于推流虚拟显示器画面及截取窗口缩略图。
   - **录制音频**：用于把 Mac 的系统声音同步到你的设备上。

   设置窗口会直接打开「系统设置」中对应的权限面板，并提供拖拽小窗方便把 Pinnace Host 拖入列表。同一页面还提供两项可选安装：**摄像头扩展**（安装后在「系统设置」›「通用」›「登录项与扩展」中允许），以及**麦克风驱动**（需要输入管理员密码）。
2. **添加设备。** 从 [pinnace.app](https://pinnace.app) 安装 Pinnace 并与这台 Mac 配对。只需在加密通道内验证一次 Mac
   的登录密码；登录同一 iCloud 账号或同一 Tailnet 账号下的设备无需输入配对码即可自动互信。
3. **配置连接方式。** 局域网开箱即用，同一 iCloud 账号下的设备在外也会自动尝试 P2P 打洞直连。若需跨越严苛防火墙与对称
   NAT，可直接在 Pinnace Host 内登录 **Tailscale**（或自建 **Headscale**），或连接你自己的 **Cloudflare** 账号（登录前会明确展示将在账号中创建的 D1 信箱与 Realtime TURN 资源）。

之后 Pinnace Host 常驻顶部菜单栏，你可以随时查看连接状态、检查更新、配对新设备或重新打开设置。

## 隐私保护

你的设备之间直接通信，异地连接用到的全部是你自己的账号——不设任何 Pinnace 官方账号或中心中转服务器。

- **全链路端到端加密。** 移动设备与 Mac 在 5988 端口上通过 TLS 1.3 或 QUIC（含后量子混合密钥交换）通信，仅凭配对时固定的设备密钥双向认证。画面、声音、输入、摄像头以及 Codex / Claude 对话的每一个字节都在这条加密通道内传输，经不经中继都一样。
- **密码只在你的设备之间。** 受信任设备在加密通道内发送 Mac 登录密码，以解锁屏幕或填充系统认证提示；Mac 直接交由系统登录服务核验，绝不在磁盘上保存明文。输错密码会被限速：配对时，各设备合计连续输错三次后，在 Pinnace Host 重新启动前不再核验；解锁时，某台设备连续输错三次后需等待 10 秒，此后每多错一次等待时间翻倍，最长一小时。
- **你自己的 iCloud。** 受信任设备公钥与唤醒信令存放在你个人 Apple 账号的 CloudKit **私有**数据库中，只有你自己的设备能读写。
- **你自己的 Tailscale 或 Headscale。** 内置用户态 Tailnet 节点无需占用系统 VPN 即可直连你的 Tailscale 账号或自建 Headscale 控制端；直连受阻时经由官方或自定义 DERP 节点转发端到端密文。
- **你自己的 Cloudflare。** 启用后，连接请求信箱（D1 数据库）与中继凭据（Realtime TURN）均通过 OAuth + PKCE 创建在**你本人**的 Cloudflare 账号内，令牌保存在 Mac 钥匙串中。寻找直连路径时仅向公共 STUN 服务器查询公网地址映射。
- **摄像头只在使用时开启。** 只有 Mac 上有应用正在读取「Pinnace Camera」时，iPhone 的摄像头才会启动。
- **Mac 前一目了然。** 连接期间隐私屏会明确提示桌前人员这台 Mac 正在被远程使用，菜单栏图标也会实时显示已连接设备数量。

## 开发

### Mac

需要 Xcode 27.2 或更高版本，以及通过 [rustup](https://rustup.rs) 安装的 Rust stable 与以下 Apple 编译目标（两个 macOS 目标用于构建通用二进制，iOS 目标供共用的 `PinnaceCore` 包使用）：

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
git clone https://github.com/hiouttime/PinnaceHost.git
cd PinnaceHost
Mac/scripts/install.sh
```

`install.sh` 会编译 Rust 核心与菜单栏应用，安装到 `/Applications/PinnaceHost.app` 并启动。再次运行会原地替换并保持签名一致，已授予的系统权限无需重给。`Mac/scripts/package.sh` 则在 `Mac/.build/` 下打包经 Developer ID 签名并公证的通用 DMG。

若要在 Xcode 中直接开发，请先运行一次 `Core/ffi/build-apple.sh`（每次修改 `Core/` 后也需重新运行），以生成 `PinnaceCore` 的二进制框架与 Swift 绑定代码，然后再打开 `Mac/PinnaceHost.xcodeproj`。若 `xcode-select` 指向 Command Line Tools，请在 Xcode 与 SwiftPM 命令前加上 `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`（脚本内已自动处理）。

### 签名（Mac）

将你自己的 Apple 开发者团队信息写入 `Mac/Config/Local.xcconfig`（已 gitignore）：

```
DEVELOPMENT_TEAM = ABCDE12345
PINNACE_BUNDLE_ID_PREFIX = com.yourname
PINNACE_HOST_ENTITLEMENTS = $(SRCROOT)/Config/Local.entitlements
PINNACE_CLOUDFLARE_CLIENT_ID = …
```

后两项为可选项，用于开启绑定到你个人开发者与云账号的能力：

- entitlements 中加入 `com.apple.developer.system-extension.install` 以支持安装摄像头系统扩展（需付费 Apple Developer 团队并在描述文件中启用 System Extension，`install.sh` 已传入 `-allowProvisioningUpdates` 由 Xcode 自动配置）。
- 配置带 CloudKit 的 iCloud 容器（`com.apple.developer.icloud-container-identifiers` 与 `com.apple.developer.icloud-services`），即可免配对码信任同一 iCloud 账号下的设备并启用 CloudKit P2P 信令。
- `PINNACE_CLOUDFLARE_CLIENT_ID` 开启 Cloudflare OAuth 登录（填写你自己 Cloudflare 账号下的 OAuth 客户端 ID，详见 `Mac/Config/PinnaceHost.xcconfig`；内置的 Tailscale / Headscale 登录无需额外编译参数即可使用）。Windows 主机则在编译或运行时从环境变量读取它。

### Windows

在 Windows 电脑上用 Rust stable，于 `Windows/` 下运行 `cargo build --release`。编译或运行时在环境变量中设置 `PINNACE_CLOUDFLARE_CLIENT_ID` 即可启用 Cloudflare 登录；Tailscale / Headscale 登录无需额外设置。虚拟显示器使用 `Windows/drivers/sudovda/` 中的 SudoVDA 驱动；未安装时，主机推送的是电脑自己的显示器。

### Android

Android 版是一个 APK，用 Gradle 与 cargo-ndk 构建。需要带 NDK 30.0.16248370 的 Android SDK、cargo-ndk，以及 Rust 的 `aarch64-linux-android` 目标。在 `Android/` 下运行 `./gradlew :app:assembleDebug`，再运行 `scripts/run.sh` 启动主机；加上 `--pair` 会同时打开配对窗口。主机以 shell 用户身份运行，通过 Shizuku 或手机自带的无线调试启动，无需 root。目前还没有在真机上测试。

### 测试

```sh
(cd Apple/PinnaceProtocol && swift test)         # Swift 协议封装与 Cloudflare 客户端
(cd Mac/PinnaceHostKit && swift test)            # Mac 端显示、输入、窗口与编程助手能力
(cd Core && cargo test)                          # Rust 传输层、Tailnet 与编解码器（共享同一套测试向量）
```

### 协议

[`Protocol/v1.md`](Protocol/v1.md) 是客户端与 Mac 之间的权威线上协议规范：当代码实现与规范不一致时，以规范为准。控制消息采用 CBOR 编码，与视频、音频、输入、接收报告及二进制块（Blob）通道并列，另设 `version = 0` 引导流用于已授权设备的远程签名更新。

除视频包中的 NAL 单元由两端原地解析以避免逐字节拷贝外（见规范第 7 节），所有消息与载荷均由 Rust 核心中的同一套编解码器（`Core/ffi/src/codec`，经 UniFFI 暴露）完成编解码。[`Protocol/vectors/v1.json`](Protocol/vectors/v1.json) 保存了每种线上格式、每个消息分支的基准向量，由 Rust 编解码器生成（在 `Core` 下运行 `PINNACE_WRITE_VECTORS=1 cargo test -p pinnace-ffi --test vectors vectors_file_is_what_the_encoders_write`），并由 Swift 包和 Rust 核心共同读取校验。Rust 核心详情见 [`Core/README.md`](Core/README.md)。

### 摄像头扩展

`Mac/PinnaceCamera/` 是打包在主程序内的 Core Media I/O 摄像头系统扩展。主机通过其 sink 流送入解码后的手机画面，无推流时展示占位图。它仅在用户从设置窗口主动点击安装时启用，且需注意：

- 主程序必须位于 `/Applications` 下运行（`install.sh` 会自动安装到该位置，DerivedData 中的构建无法注册系统扩展）；
- macOS 仅在 `CURRENT_PROJECT_VERSION` 递增时替换已安装的系统扩展，`install.sh` 会为每次构建自动递增内部版本号；旧扩展在替换或移除后可能需重启 Mac 才会彻底卸载。

可通过 `systemextensionsctl list` 查看扩展状态，并在系统「控制台（Console）」应用中查看扩展日志。

### 目录结构

```
Core/                         pinnace-core（纯安全 Rust）：帧协议、P-256 身份密钥、TLS 1.3 / QUIC、ICE、PathGroup 多路径调度
                              以及内置用户态 Tailscale / Headscale；ffi/ 提供 UniFFI 绑定与 CBOR 编解码器
  host/                       pinnace-host-common：准入、配对、身份与信任、连接数限制、隐私遮罩规则与 Opus 声音，
                              由 Windows 与 Android 主机共用（Mac 主机在 Swift 中做同样的事）
Protocol/                     线上协议 v1 规范文档与跨语言共享测试向量
Apple/                        Mac 主机与 Apple 客户端共用的 Swift 包
  PinnaceCore/                由 Core/ffi/build-apple.sh 构建生成的 Rust 核心 Swift 包
  PinnaceProtocol/            线上协议与 Cloudflare 信令/中继的 Swift 封装
    PinnaceProtocol/          重导出的编解码模型、配对调度、设备身份与信箱协议
    PinnaceCloudflare/        Cloudflare OAuth、D1 信令信箱与 Realtime TURN 凭据
Mac/                          macOS 主机
  PinnaceHost.xcodeproj       菜单栏 app 的 Xcode 工程
  PinnaceHost/                macOS 应用源码
    App/                      应用生命周期、菜单栏场景、设置窗口与 HostUpdater 自动/远程更新
    Session/                  HostModel、MacDesk、StageWindows、StagePointer、FrontAppFeed、AuthPromptFeed 与 PasteboardFeed
    Relay/                    5988 端口监听器、每台已连接设备各自独立的 RelaySession，以及 FileInbox
    Remote/                   跨 iCloud CloudKit、Tailscale / Headscale 与 Cloudflare 的远程接入
    Camera/                   摄像头系统扩展安装与视频帧喂入
    Microphone/               麦克风驱动安装
    Trust/                    设备准入、动态配对码、登录密码校验、本机名称与地址
    Permissions/              辅助功能、屏幕录制与录制音频权限状态追踪
    Views/                    菜单栏面板、配对页、Tailscale / Cloudflare 配置区与首次设置向导
  PinnaceCamera/              Core Media I/O 摄像头系统扩展
  PinnaceMic/                 CoreAudio 插件，让设备成为 Mac 的麦克风（Harness/ 不安装地测试它）
  PinnaceHostKit/             与界面解耦的 Mac 系统集成能力
    Display/                  虚拟显示器、全黑隐私屏、锁屏控制与 Dock hold
    Capture/                  ScreenCaptureKit 采集、自适应 HEVC 与 AAC-ELD 编码、系统音频捕获、屏幕预览
    Input/                    指针及其形状、按键注入与键盘布局映射
    Windows/                  应用与窗口枚举、跨虚拟屏窗口调度、SkyLight 窗口事件
    Accessibility/            焦点与文本光标追踪、菜单栏、程序坞右键菜单、系统认证弹窗自动填充
    TouchBar/                 模拟 Touch Bar 读取、点按与连续滑块控制
    Agents/                   Codex 与 Claude Code 会话发现、实时时间线、消息发送与工具审批
    System/                   统一日志与集中声明的 macOS 私有接口
  Config/                     构建配置、Info.plist 与 entitlements
  scripts/                    install.sh、package.sh、build-dmg.sh、check-mic-driver.sh、forget-displays.swift、check-localization.py、dmg/
Windows/                      Windows 主机（Rust，基于 Core/）
  src/                        会话、远程接入、托盘、安装与更新
  ui/                         托盘面板与欢迎指南（Slint）
  drivers/sudovda/            SudoVDA 虚拟显示器驱动
  probe/                      用于从另一台机器经真实网络测试主机的替身手机
Android/                      Android 主机（Gradle 工程）
  app/                        Compose 界面与输入法
  core/                       Rust 主机
  platform/                   由 app_process 以 shell 用户身份启动的 Java 子进程
  scripts/                    run.sh
```

依赖严格单向流动：主程序使用各本地包，`PinnaceHostKit` 依赖 `PinnaceProtocol`，而 `PinnaceProtocol` 仅依赖 `PinnaceCore` 与 Apple 系统框架。Windows 与 Android 主机在仓库内只依赖 `Core/` 与 `Core/host/`。

### 私有系统接口

Mac 端依赖若干 macOS 未公开的系统接口，因此无法沙盒化，也不能上架 Mac App Store。它们集中声明在
`Mac/PinnaceHostKit/Sources/CGVirtualDisplay` 和
`Mac/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift` 中，或在使用处声明：

- `CGVirtualDisplay`（CoreGraphics）：创建按会话定制尺寸的虚拟视网膜显示器。
- SkyLight 窗口通知、窗口属性查询与屏幕外窗口缩略图截取。
- `CGSCurrentCursorSeed` 与 `CGSSetConnectionProperty`（SkyLight）：读取指针形状，设备据此绘制指针。
- `CoreDockSetAutoHideEnabled` 等 `CoreDock` 接口：会话期间保持 Dock 的设置（Dock hold）。
- `_AXUIElementGetWindow`：判断辅助功能元素所属的 `CGWindowID`。
- `TCCAccessPreflight` 和 `TCCAccessRequest`（TCC）：查询与请求系统音频录制权限。
- `DFRTouchBarSimulatorCreate`（DFRFoundation）：让无实体 Touch Bar 的 Mac 上的应用照常构建 Touch Bar 内容。
- `SACLockScreenImmediate`（login）：会话结束时重新锁定 Mac 屏幕。

每块虚拟显示器复用四个固定序列号之一，避免 ColorSync 无限累积显示器色彩配置导致应用切前台卡顿；`sudo swift Mac/scripts/forget-displays.swift` 可清理其他虚拟显示器工具遗留的记录。

## 参与贡献

欢迎提交问题反馈、想法和 pull request。动手前请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md)，简而言之：

- 较大的改动请先开一个 [issue](https://github.com/hiouttime/PinnaceHost/issues) 对齐方案。
- 线上协议变更必须从 `Protocol/v1.md` 开始，并在同一个 pull request 中同步更新测试向量及 Rust / Swift 两端实现。
- 提交前请完整运行上方三套测试。

## 贡献者

感谢每一位帮助打造 Pinnace Host 的贡献者。

<a href="https://github.com/hiouttime/PinnaceHost/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=hiouttime/PinnaceHost" alt="贡献者">
</a>

## 致谢

- [snug](https://github.com/zephyr4123/snug)：特别感谢此项目带来的灵感，作者重新定义了远程桌面体验。
- [PermissionFlow](https://github.com/jaywcjlove/PermissionFlow)：优雅直观的权限引导组件，非常好用！

## 许可证

Apache License 2.0，见 [LICENSE](LICENSE)。`Core/vendor/` 下引入的第三方 crate 保留各自的许可证。
