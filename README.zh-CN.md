<div align="center">

<img src=".github/icon.png" width="128" height="128" alt="Pinnace Host 图标">

# Pinnace Host

**Mac 远程桌面服务端，[Pinnace](https://pinnace.app) 背后的那台 Mac。**

[English](README.md) | 简体中文

[![License](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
![macOS 15+](https://img.shields.io/badge/macOS-15%2B-black?logo=apple)
![Apple silicon | Intel](https://img.shields.io/badge/Mac-Apple%20silicon%20%7C%20Intel-555)
![Swift 6.2](https://img.shields.io/badge/Swift-6.2-F05138?logo=swift&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust)

</div>

Pinnace Host 是 [Pinnace App](https://pinnace.app) 的桌面服务端。

Pinnace 是一款重塑触控体验的远程桌面软件，精心设计的交互与界面，为你带来在移动设备上更舒适的操作体验。

我们开源了 Pinnace Host 服务端及协议，我们希望让你用的安心，得知我们没有，也绝不会截取、收集你的屏幕信息及操作。你可以尽情审计，也欢迎一起添砖加瓦。

## 功能

- **1:1 视网膜专属显示器。** Mac 端按你设备的尺寸和比例新建一块虚拟显示器，用 HEVC 推流：文字不用双指放大也清晰，
  终端按手机的宽度换行，桌上的显示器布局纹丝不动。
- **侧边快捷栏与修饰键。** ⌘C、⌘V 一点即用，还有完整的 ⌃ ⌥ ⌘ 一排：按快捷键、在终端里 ⌃C，或批准 Claude Code
  的工具调用都很顺手。
- **原生菜单与 Touch Bar。** 前台 app 的菜单栏和 Touch Bar 变成触控控件：文件、编辑、审阅以及每个 app 自己的命令，
  手指一点就到。
- **原生输入与听写。** 直接用设备自己的键盘、自动纠错、语音听写和输入法，中文与日本語都行；文字直接输入到 Mac 上
  当前的文本框。
- **窗口与程序坞总览抽屉。** 所有窗口的实时缩略图按 app 分组，程序坞就在旁边；点一下，它就铺满你的屏幕。
- **声音。** Mac 本机的声音在你的设备上播放。
- **从设备解锁。** 知道登录密码的设备可以解锁一台锁屏的 Mac，会话结束后 Mac 会重新锁上。
- **隐私屏幕。** 你连接期间，Mac 自己的显示器会被遮住，坐在电脑前的人看不到会话内容。
- **iPhone 当摄像头。** 可选的「Pinnace Camera」让 Mac 上的 FaceTime、Zoom 等所有摄像头 app 都能用上 iPhone 的摄像头。
- **随处连接。** 同一网络下设备会自己找到 Mac；在外面两端直接穿透 NAT 连接，不行时退回到你自己 Cloudflare 账号里的中继。

## 安装

1. 从 [Releases](https://github.com/hiouttime/PinnaceHost/releases) 下载 `PinnaceHost-<版本>.dmg`，打开后把
   Pinnace Host 拖到「应用程序」。
2. 打开 Pinnace Host，按设置窗口的引导完成设置（见[快速开始](#快速开始)）。

需要 macOS 15 或更高版本的 Mac，Apple 芯片和 Intel 均可。Intel Mac 只推 SDR 画面，没有 HDR 和 4:4:4 全色度。
目前发布的都是预览版，可能还有问题。

## 快速开始

第一次打开 Pinnace Host 时，设置窗口会带你完成三步：

1. **授予权限。**
   - **辅助功能**：用于点击、滚动和打字，读取菜单和 Touch Bar，以及摆放窗口。
   - **屏幕录制**：用于推流你设备的显示器和显示窗口预览。
   - **录制音频**：用于把 Mac 的声音传到你的设备上。

   设置窗口会打开每项权限在「系统设置」里对应的面板，旁边附一个小窗，把 Pinnace Host 拖进列表即可。
   这一步还可以安装**可选的摄像头**：点「安装」，然后在「系统设置」›「通用」›「登录项与扩展」里允许它。
2. **添加设备。** 从 [pinnace.app](https://pinnace.app) 安装 Pinnace，与这台 Mac 配对。只需输入一次 Mac 的登录密码；
   登录了同一 iCloud 账号的设备无需配对即被信任。
3. **配置连接方式。** 局域网开箱即用。要从别处连接，登录你的 Cloudflare 账号；登录之前，Mac 端会先告诉你它会在账号里
   创建哪些资源。

之后 Pinnace Host 常驻菜单栏，你可以在那里看到连接情况、配对新设备或重新打开设置。

## 隐私保护

你的设备之间直接通信，其余用到的都是你自己的账号。

- **端到端加密。** 手机和 Mac 在 5988 端口上用 TLS 1.3 或 QUIC 通信，只凭配对时固定下来的设备密钥互相认可。屏幕、
  声音、输入和摄像头的每个字节都在这条加密通道里传输，经不经中继都一样。
- **密码只在你的设备之间。** 设备在加密通道里把 Mac 的登录密码发送一次，以便之后解锁 Mac；Mac 像登录窗口那样校验它，
  不会保存。只有输入了 Mac 上显示的配对码、或在同一 iCloud 账号下的设备才能走到这一步，并且每 15 分钟最多接受三次
  错误密码。
- **你自己的 iCloud。** 受信任的设备列表存放在你 iCloud 账号的 CloudKit **私有**数据库中，只有你能读取。
- **你自己的 Cloudflare。** 远程连接使用的是**你**的 Cloudflare 账号里的资源（一个作为连接请求信箱的 D1 数据库，
  以及一个 Realtime TURN 密钥），通过 OAuth 和 PKCE 登录，令牌保存在 Mac 的钥匙串里。寻找直连路径时，还会向公共
  STUN 服务器查询 Mac 的公网地址。
- **摄像头只在使用时开启。** 只有 Mac 上有 app 正在使用「Pinnace Camera」时，iPhone 的摄像头才会打开。
- **Mac 前一目了然。** 设备连接期间，隐私屏幕会提示坐在 Mac 前的人它正在被远程使用，菜单栏也会显示有几台设备已连接。

## 开发

### 从源码构建

需要 Xcode 27.2 或更高版本，以及通过 [rustup](https://rustup.rs) 安装的 Rust stable 和这些 Apple 目标（两个 Mac 目标
是因为 app 是通用二进制，iOS 目标是因为同一个 `PinnaceCore` 包也给手机 app 用）：

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim
git clone https://github.com/hiouttime/PinnaceHost.git
cd PinnaceHost
scripts/install.sh
```

`install.sh` 会编译 Rust 核心和 app，放到 `/Applications/PinnaceHost.app` 并打开。再次运行会原地替换并保持签名不变，
已经授予的权限不用重新给。`scripts/package.sh` 则在 `.build/` 里生成 Developer ID 签名并公证过的 DMG，里面是同时支持
Apple 芯片和 Intel 的通用 app。

要在 Xcode 里开发，先运行一次 `Core/ffi/build-apple.sh`（改了 `Core/` 之后也要重新运行），因为 `PinnaceCore` 包的
二进制和生成的 Swift 是构建产物。然后打开 `PinnaceHost.xcodeproj`。如果 `xcode-select` 指向 Command Line Tools，
Xcode 和 SwiftPM 命令前要加上 `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`；脚本里已经加了。

### 签名

把你自己的 Apple team 写进 `Config/Local.xcconfig`（已被 gitignore）：

```
DEVELOPMENT_TEAM = ABCDE12345
PINNACE_BUNDLE_ID_PREFIX = com.yourname
PINNACE_HOST_ENTITLEMENTS = $(SRCROOT)/Config/Local.entitlements
PINNACE_CLOUDFLARE_CLIENT_ID = …
```

后两项是可选的，用来开启需要你自己的能力才能用的功能：

- entitlements 里加上 `com.apple.developer.system-extension.install`，就能安装摄像头。需要付费的 Apple Developer team，
  并且描述文件包含 System Extension 能力；`install.sh` 带了 `-allowProvisioningUpdates`，Xcode 可以自动加上。
- 带 CloudKit 的 iCloud 容器（`com.apple.developer.icloud-container-identifiers` 和
  `com.apple.developer.icloud-services`），用于不经配对直接信任同一 iCloud 账号下的设备。Mac 端从自己的签名里读出
  容器，手机端必须使用同一个容器。
- `PINNACE_CLOUDFLARE_CLIENT_ID` 开启远程连接，填你自己 Cloudflare 账号里的 OAuth 客户端；客户端需要什么配置，见
  `Config/PinnaceHost.xcconfig`。

### 测试

```sh
(cd Packages/PinnaceProtocol && swift test)      # Swift 协议和 Cloudflare 客户端
(cd Packages/PinnaceHostKit && swift test)       # Mac 端的各项能力
(cd Core && cargo test)                          # Rust 核心，使用同一套测试向量
```

### 协议

[`Protocol/v1.md`](Protocol/v1.md) 是手机和 Mac 之间的线上协议，以它为准：实现和规范不一致时，以规范为准。控制消息
用 CBOR 编码，和视频、音频、输入通道并列。

[`Protocol/vectors/v1.json`](Protocol/vectors/v1.json) 由 Swift 编码器写出
（`PINNACE_WRITE_VECTORS=1 swift test --filter vectorsFileIsWhatTheSwiftEncodersWrite`），Swift 包和 Rust 核心都会
读回来校验，两边不会悄悄跑偏。Rust 核心的说明见 [`Core/README.md`](Core/README.md)。

### 摄像头扩展

`PinnaceCamera/` 是一个 Core Media I/O 摄像头扩展，作为系统扩展打包在 app 里。Mac 端通过它的 sink 流把手机的画面
送进去；没有手机在发送时显示占位画面。它只在你要求时从设置窗口安装，并且：

- app 必须从 `/Applications` 运行（`install.sh` 会放到那里；DerivedData 里的构建装不上扩展）；
- macOS 只会用不同版本号替换已安装的扩展，所以 `install.sh` 给每次构建一个新的 `CURRENT_PROJECT_VERSION`。被替换或
  移除的扩展可能要等 Mac 重启后才会卸载。

`systemextensionsctl list` 可以查看已安装的扩展。扩展的日志在「控制台」里，不在 Xcode 里。

### 目录结构

```
PinnaceHost.xcodeproj         菜单栏 app 的工程
PinnaceHost/                  app 源码
  App/                        app 的场景：菜单栏面板和设置窗口
  Session/                    HostModel 管理会话；StageWindows、StagePointer、FrontAppFeed 负责手机显示器上的
                              事情：窗口、指针、菜单、Touch Bar、文本焦点
  Relay/                      5988 端口的监听，以及每台已连接手机的 RelaySession
  Remote/                     经由 Cloudflare 的远程连接
  Camera/                     安装摄像头扩展，并把手机的画面送进去
  Trust/                      哪些手机可以连接、配对、登录密码校验、本机名称和地址
  Permissions/                辅助功能、屏幕录制和录制音频权限的当前状态
  Views/                      菜单栏面板、配对和设置界面
PinnaceCamera/                摄像头扩展
Packages/PinnaceProtocol/     手机和 Mac 之间的线上格式（Swift），附带测试
  PinnaceProtocol/            传输、消息、配对、身份，以及消息携带的模型
  PinnaceCloudflare/          远程连接用到的 Cloudflare 账号、信箱和 TURN 凭据
Packages/PinnaceCore/         Rust 核心的 Swift 包，由 Core/ffi/build-apple.sh 构建
Packages/PinnaceHostKit/      Mac 端在系统上做的事，不含界面
  Display/                    虚拟显示器、隐私屏幕、锁屏
  Capture/                    ScreenCaptureKit 采集、HEVC 和 AAC-ELD 编码、系统声音、预览
  Input/                      指针、按键、键盘布局
  Windows/                    列出 app 和窗口、把窗口挪到手机显示器、窗口服务器事件
  Accessibility/              焦点、焦点文本、菜单栏
  TouchBar/                   读取 app 的 Touch Bar
  System/                     日志，以及集中在一处的私有系统调用
Core/                         pinnace-core，协议的 Rust 实现：帧、消息、密钥、配对，以及各种承载方式
                              （基于流的 TLS、QUIC、ICE）；vendor/ 里是两个打过补丁的 crate，见 Core/Cargo.toml
Protocol/                     线上协议 v1：规范和共用的测试向量
Config/                       构建设置、Info.plist 和 entitlements
scripts/                      install.sh、package.sh、forget-displays.swift
```

依赖只有一个方向：app 使用这些包，`PinnaceHostKit` 使用 `PinnaceProtocol`，`PinnaceProtocol` 只依赖 Apple 的框架，
所以客户端可以只依赖它。

### 私有系统接口

Mac 端用到了几个 macOS 未公开的接口，因此不能沙盒化，也不能上架 Mac App Store。它们声明在
`Packages/PinnaceHostKit/Sources/CGVirtualDisplay` 和
`Packages/PinnaceHostKit/Sources/PinnaceHostKit/System/PrivateAPI.swift` 里，或在使用处按名字加载：

- `CGVirtualDisplay`（CoreGraphics），用于手机的显示器。
- SkyLight 的窗口通知、窗口查询和屏幕外窗口截取。
- `_AXUIElementGetWindow`，用于判断一个辅助功能元素属于哪个窗口。
- `TCCAccessPreflight` 和 `TCCAccessRequest`（TCC），用于录制音频权限。
- `DFRTouchBarSimulatorCreate`（DFRFoundation），让没有 Touch Bar 的 Mac 上的 app 也会构建 Touch Bar。
- `SACLockScreenImmediate`（login），连接时 Mac 是锁着的，会话结束后用它重新锁上。

每块虚拟显示器都使用四个固定序列号之一。ColorSync 会为每个新序列号永久登记一个设备，残留几十个之后，app 切到前台时
会卡上好几秒；`sudo swift scripts/forget-displays.swift` 可以清掉其他工具留下的残留。

## 参与贡献

欢迎提交问题反馈、想法和 pull request。动手前请先读 [CONTRIBUTING.md](CONTRIBUTING.md)，简单来说：

- 较大的改动请先开一个 [issue](https://github.com/hiouttime/PinnaceHost/issues)，先就做法达成一致。
- 改线上协议要从 `Protocol/v1.md` 开始，并在同一个 pull request 里更新测试向量和两种实现。
- 提交前运行上面的测试。

## 贡献者

感谢每一位帮助打造 Pinnace Host 的人。

<a href="https://github.com/hiouttime/PinnaceHost/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=hiouttime/PinnaceHost" alt="贡献者">
</a>

## 致谢

- [snug](https://github.com/zephyr4123/snug)：特别感谢此项目为我带来的灵感，作者重新定义了我的远程体验。
- [PermissionFlow](https://github.com/jaywcjlove/PermissionFlow)：优雅，直观的权限授权，非常好用！

## 许可证

Apache License 2.0，见 [LICENSE](LICENSE)。`Core/vendor/` 下引入的 crate 保留各自的许可证。
