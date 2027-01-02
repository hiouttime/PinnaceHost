<div align="center">

<img src=".github/icon.png" width="128" height="128" alt="Pinnace Host 图标">

# Pinnace Host

**[Pinnace](https://pinnace.app) 背后的远程桌面与编程智能体服务端，支持 Mac、Windows 与 Android。**

[English](README.md) | 简体中文

[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-black?logo=apple)
![Windows 10/11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows)
![Android 14+](https://img.shields.io/badge/Android-14%2B-3DDC84?logo=android&logoColor=white)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust)

</div>

Pinnace Host 是 [Pinnace App](https://pinnace.app) 的服务端，可运行在 Mac、Windows 与 Android 上。

Pinnace 是一款为触控重塑的远程桌面与编程智能体软件。从手机、平板到折叠屏，精心打磨的交互与界面让你在移动设备上操作电脑依然从容顺手；同时直接接入电脑上的官方编程智能体客户端，充分发挥模型本身的能力。

我们开源了 Pinnace Host 服务端及底层通信协议，希望让你用得安心：我们没有、也绝不会截取或收集你的屏幕画面与任何操作。你可以尽情审计每一行代码，也欢迎一起添砖加瓦。

## 平台

| | Mac | Windows | Android |
| --- | --- | --- | --- |
| **系统要求** | macOS 15+（Apple 芯片与 Intel） | Windows 10 或 11（`x64` 与 `arm64`） | Android 14+（`arm64-v8a`，无需 root） |
| **画面** | HEVC（Apple 芯片支持 HDR 与 4:4:4；Intel 为 SDR 4:2:0） | GPU H.264 / HEVC（能编码 4:4:4 的 Intel 与 NVIDIA 显卡支持 4:4:4；OpenH264 软件回退） | H.264 / HEVC |
| **声音** | ✓（AAC-ELD） | ✓（Opus） | ✓ |
| **文本输入与剪贴板** | ✓ | ✓ | ✓ |
| **启动器** | ✓ | ✓ | ✓ |
| **菜单栏** | ✓ | ✓ | — |
| **隐私屏与远程解锁** | ✓ | ✓ | ✓ |
| **麦克风** | ✓（`PinnaceMic` 驱动） | ✓（模拟 USB 麦克风） | — |
| **摄像头** | ✓（摄像头扩展） | ✓（Windows 11） | — |
| **文件传输** | ✓ | ✓ | — |
| **Touch Bar、模拟器** | ✓ | — | — |
| **编程智能体** | ✓ | ✓ | — |
| **远程接入** | iCloud、Tailscale / Headscale、Cloudflare | Tailscale / Headscale、Cloudflare | Tailscale / Headscale、Cloudflare |

## 功能

- **贴合设备的专属显示器。** 桌面端按你当前设备的屏幕尺寸和比例创建虚拟显示器（支持窗口、镜像与扩展三种模式）：文字不用双指缩放也清晰，终端按屏幕宽度自然换行，桌上的物理显示器排列保持不动。切入画中画小窗时平滑降至 1 fps，声音照常播放。
- **菜单栏、窗口与模拟器。** 前台应用的菜单栏、程序坞右键菜单、打开窗口的实时缩略图、Touch Bar 控件以及运行中的 Xcode 模拟器，都会直接转化为设备上的原生触控操作。画面流不含鼠标指针，由客户端按主机指针形状在本地绘制。
- **原生输入与剪贴板。** 直接使用移动设备自带的键盘、自动纠错、语音听写和中日英输入法；点进输入框时键盘自动跟随弹出，复制的文本双向同步，从设备发送的文件直接存入「下载」文件夹；使用 Mac 客户端时，还可以与 Mac 或 Windows 主机双向拖放、复制粘贴文件与文件夹。
- **接入官方编程智能体客户端。** 直接连接 Mac 或 PC 上安装的官方编程智能体客户端，保留官方客户端完整的提示词调校、本地工具、工作区上下文与登录状态，在手机、平板或另一台电脑上随时查看改动、回答提问并审批操作。
- **摄像头、麦克风与解锁。** 让手机的多焦段镜头和麦克风作为电脑的摄像头与音频输入——仅在电脑上有应用正在采集时才会开启。支持远程解锁锁屏、用面容 ID 自动填写 macOS Touch ID / 密码弹窗，并在连接期间用全黑隐私屏遮住物理显示器。
- **随处连接。** 同一局域网下自动发现设备；出门在外时，可通过同一 iCloud 账号 P2P 打洞直连、通过内置用户态 **Tailscale / Headscale** 节点组网（无需安装系统 VPN），或使用你自己 **Cloudflare** 账号里的信箱与 TURN 中继连接。网络封锁或限速 UDP 时，会改用 TCP 直连或经 TLS 中继。

## 安装与快速开始（Mac）

1. 从 [Releases](https://github.com/hiouttime/PinnaceHost/releases) 下载 `PinnaceHost-<版本>.dmg`，打开后将 **Pinnace Host** 拖入「应用程序」。
2. 打开 **Pinnace Host**，按设置向导完成三步配置：
   - **授予权限：** 开启**辅助功能**（点击与输入、读取菜单栏与 Touch Bar、摆放窗口）、**屏幕录制**（推流虚拟显示器与截取窗口缩略图）和**录制音频**（同步系统声音）。同一页面还可按需安装**摄像头扩展**与**麦克风驱动**。
   - **添加设备：** 从 [pinnace.app](https://pinnace.app) 安装 Pinnace，在加密通道内验证一次电脑的登录密码即可完成配对；登录同一 iCloud 账号或同一 Tailnet 账号的设备免输配对码自动互信。电脑账户没有设置密码时不再验证密码，凭配对码或上述互信即可。
   - **配置异地连接：** 局域网与同账号 iCloud P2P 开箱即用。若需跨越严苛防火墙与对称 NAT，可直接在 Pinnace Host 内登录 **Tailscale / Headscale** 或连接你自己的 **Cloudflare** 账号。

发布分为两个通道：`vX.Y.Z` 是正式版，`vX.Y.Z-beta.N` 是测试版（pre-release）。每个版本只在自身通道内自动更新；如需切换通道，手动安装另一通道的 DMG 即可。

## 隐私保护

你的设备之间直接通信，异地连接用到的全部是你自己的账号——不设任何 Pinnace 官方账号或中心服务器。

- **全程端到端加密。** 客户端与服务端在 `5988` 端口上通过 TLS 1.3 或 QUIC（采用 `X25519MLKEM768` 后量子混合密钥交换）通信，仅凭配对时固定的设备公钥双向认证。画面、声音、输入、摄像头、文件与智能体会话全部在这条加密通道内传输，直连或经中继都一样。
- **密码留在你的设备之间。** 登录密码在加密通道内传输，直接交由系统登录服务核验，不在服务端磁盘上保存明文，并对连续输错做限速与锁定保护。
- **你自己的账号。** iCloud 信令与设备列表存放在你个人 Apple 账号的**私有** iCloud 存储中；内置 Tailnet 节点直连你的 Tailscale 或 Headscale 账号；Cloudflare 通过 OAuth + PKCE 在**你本人**的 Cloudflare 账号内创建 D1 信箱与 Realtime TURN 凭据。
- **仅在使用时开启。** 远端摄像头与麦克风严格仅在电脑上有应用正在读取时才开启采集；远程连接期间物理显示器会展示隐私遮罩，并在菜单栏/托盘显示当前连接状态。

## 开发与参与贡献

欢迎使用中文或英文提交 Issue 与 Pull Request。关于源码架构、目录结构、线上协议规范、macOS 私有系统接口，以及 Mac、Windows、Android 三端从源码构建和测试的详细说明，请参阅 **[开发与贡献指南（CONTRIBUTING.zh-CN.md）](CONTRIBUTING.zh-CN.md)**（[English](CONTRIBUTING.md)）。

如发现安全相关问题，请通过 [GitHub Security Advisories](https://github.com/hiouttime/PinnaceHost/security/advisories/new) 私密报告，请勿在公开 Issue 中披露。

## 贡献者

感谢每一位帮助打造 Pinnace Host 的贡献者。

<a href="https://github.com/hiouttime/PinnaceHost/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=hiouttime/PinnaceHost" alt="贡献者">
</a>

## 致谢

- [snug](https://github.com/zephyr4123/snug)：特别感谢此项目带来的灵感，作者重新定义了远程桌面体验。
- [PermissionFlow](https://github.com/jaywcjlove/PermissionFlow)：优雅直观的权限引导组件，非常好用！
- [@Lakr233](https://github.com/Lakr233) 的 [ListViewKit](https://github.com/Lakr233/ListViewKit)、[MarkdownView](https://github.com/Lakr233/MarkdownView)、[Litext](https://github.com/Lakr233/Litext) 与 [DisplayLink](https://github.com/Lakr233/DisplayLink)：提供了流畅的高刷列表排版、流式 Markdown 渲染与富文本组件。
- [AirBuild](https://air.build)：提供了顺畅的构建、模拟器测试、崩溃与反馈收集及发布工作流。

## 许可证

Apache License 2.0，见 [LICENSE](LICENSE)。`Core/vendor/` 下引入的第三方 crate 保留各自的许可证。
