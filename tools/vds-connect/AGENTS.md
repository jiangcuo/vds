# vds-connect — 设计与约束

改本工具时先读根目录 `AGENTS.md`；改完在同一次改动里更新本文件。

## 职责

打开 PVE「控制台 → RDP」下载的 `.vds` 文件（`application/x-vds`，`key=value` 格式，字段见 `src/main.rs`
顶部），启动 FreeRDP（Windows 也支持原生 `mstsc.exe`）连接：

- `transport=tcp`：客户端直接连 `address:port`；
- `transport=websocket`：在 `127.0.0.1` 上开一个本地端口，把 RDP 字节流经 `wss://` 转发（`src/tunnel.rs`，
  rustls + 证书指纹 `ws_fingerprint` 校验），客户端连这个本地端口。

FreeRDP 按 `rdp_fingerprint` 校验 RDP 证书（`/cert:fingerprint:sha256:`）；`mstsc.exe` 不支持指纹固定，
由 Windows 默认机制处理证书。若 `.vds` 文件包含 `delete-this-file=1`，读取并解析成功后会立刻删除该
`.vds` 文件（删除失败仅记告警，不中断连接）。

不带 `.vds` 参数启动（或传 `--config` / `--settings`）时，自动创建 `~/.vds-connect/config.toml`（若不存在
则写入带注释的默认模板）并调起系统文本编辑器打开它（Windows `notepad.exe`、macOS `open -t`、Linux
`xdg-open`）。

## 模块

| 文件 | 内容 |
|---|---|
| `main.rs` | 参数（路径、`file://` URI、`--config`）、`.vds` 解析、日志、`connect()` 主流程 |
| `config.rs` | `~/.vds-connect/config.toml`（零依赖 TOML 子集解析）、默认模板生成、调起编辑器 |
| `finder.rs` | 找 FreeRDP 客户端 |
| `launcher.rs` | 拼 FreeRDP 参数并等它退出 |
| `mstsc.rs` | 只在 Windows 编译：DPAPI 加密 `password 51:b:`、临时 UTF-16LE `.rdp` 文件、拉起 `mstsc.exe` 并退出即删 |
| `tunnel.rs` | WebSocket 隧道 |
| `macos.rs` | 只在 macOS 编译：`NSApplication` 委托接收 Finder 打开的文件；无文件启动时打开配置并退出 |

配置与环境变量优先级：

- FreeRDP 路径：`FREERDP_PATH` > `config.toml` 的 `[freerdp] path` > 默认目录（Windows 为本程序所在目录；
  macOS 为本程序旁边的 `MacFreeRDP.app/Contents/MacOS`、`/opt/homebrew/bin`、`/usr/local/bin`；其它系统
  `/usr/local/bin`、`/usr/bin`）> `PATH`。
- FreeRDP 附加参数：`FREERDP_ARGS` > `config.toml` 的 `[freerdp] args`（追加在默认参数之后以覆盖默认值）。
- Windows 客户端选择：`config.toml` 顶层 `client = "freerdp"`（默认）或 `"mstsc"`（仅 Windows 生效，其它平台
  记录告警并回退 FreeRDP）；`[mstsc]` 段配置 `fullscreen`、`dynamic_resolution`、`sound`、`clipboard`、
  `multimon`、`extra_rdp`。

日志：Windows `%LOCALAPPDATA%\vds-connect\vds-connect.log`，macOS `~/Library/Logs/vds-connect/vds-connect.log`，
其它系统临时目录下的 `vds-connect.log`；从终端运行时同时输出到 stderr。

## macOS 接收文件

Finder 双击文件时不会把路径放进命令行参数，而是启动 app 后发 Apple Event，由 `NSApplication` 交给委托的
`application:openURLs:`。所以没有命令行参数时，`macos::run` 跑事件循环：每收到一个文件就在新线程里跑一次
`connect()`，事件循环继续，运行中再双击的文件（LaunchServices 发给已运行的 app）也会各开一个会话；最后一个
会话结束时以它的客户端退出码退出。启动时带的文件在 `applicationDidFinishLaunching:` 之前到达，到那时还
没收到文件说明用户直接打开了应用，自动打开 `~/.vds-connect/config.toml` 后退出。app 用 Accessory 激活策略，
不占 Dock 和菜单栏。

`unsafe` 只出现在 `macos.rs`（objc2 的类声明和 AppKit 调用）和 `mstsc.rs`（Win32 `CryptProtectData` /
`LocalFree` 及明文擦除），每处都写 `// SAFETY:`。

## 工具链

独立 crate，不在 libvds workspace 里，固定 Rust 1.77.2（最后一个支持 Windows 7 的版本）。目标：
`x86_64-pc-windows-msvc`（静态 CRT，不需要 VC 运行库）、`aarch64/x86_64-apple-darwin`、
`x86_64/aarch64-unknown-linux-musl`（静态）。依赖见 `Cargo.toml`，新增依赖要人类批准。

## 打包

`.github/workflows/vds-connect.yml` 构建，tag 时发到 GitHub release：

| 包 | 工具 | 构建机 | FreeRDP |
|---|---|---|---|
| deb（amd64、arm64） | cargo-packager | ubuntu-24.04(-arm) | 依赖 `freerdp3-sdl \| freerdp-sdl \| freerdp2-x11` |
| rpm（x86_64、aarch64） | cargo-generate-rpm | 同上 | 依赖 `freerdp` |
| Windows `*-setup.exe`（NSIS，x64） | cargo-packager | windows-latest | CI 在 MSYS2 UCRT64 从固定 commit 的 FreeRDP 源码编出 SDL3 `sdl-freerdp.exe`（开启 `WITH_MEDIA_FOUNDATION=ON`、`WITH_GFX_H264=ON`、`WITH_INTERNAL_RC4/MD4/MD5=ON`，并按 commit 缓存），连同其运行时 DLL 一起装在 `vds-connect.exe` 旁边 |
| macOS `.dmg`（universal） | cargo-packager 出 `.app`，`hdiutil` 出 dmg | macos-latest | 自带 `jiangcuo/freerdp-macos` 的 `MacFreeRDP.app`（按 `.sha256` 校验），放在 `Contents/MacOS/`；需要 macOS 15 |

配置在 `Cargo.toml` 的 `[package.metadata.packager]` 和 `[package.metadata.generate-rpm]`。`.vds` 关联：

- deb / rpm：`packaging/vds-connect.desktop`（`MimeType=application/x-vds`，也出现在应用菜单里以便直接点击
  打开配置文件）+ `packaging/vds-connect.xml`（shared-mime-info，`*.vds`），由系统的 dpkg/rpm 触发器更新数据库；
- Windows：NSIS 默认 `perMachine`（安装到 `Program Files`），写注册表 `.vds` 关联并创建开始菜单快捷方式；
- macOS：`Info.plist` 的 `CFBundleDocumentTypes`。

配置了仓库 Secrets（`APPLE_CERTIFICATE`、`APPLE_CERTIFICATE_PASSWORD`、`APPLE_ID`、`APPLE_APP_PASSWORD`）时，
CI 用 `Developer ID Application` 证书由内向外做 Hardened Runtime 签名，并对 `.dmg` 提交 `notarytool` 公证与
`stapler` 装订票据；未配置 Secrets 时自动回退为临时签名（`codesign -s -`，首次打开需右键「打开」放行）。
macOS 编译时把 `MACOSX_DEPLOYMENT_TARGET` 设为 `Cargo.toml` 的 `minimum-system-version`（`15.0`）。

图标源文件是 `packaging/icons/vds-connect.svg`，PNG/`.ico`/`.icns` 不入库，由 `packaging/icons/render.sh`
（rsvg-convert、icotool、png2icns）生成到 `packaging/icons/out/`，CI 的 `icons` job 负责运行。PVE 网页里
RDP 菜单的 16×16 图标也取自这里。

本地打 Linux 包：

```bash
packaging/icons/render.sh
cargo build --release --target x86_64-unknown-linux-musl
cargo packager --release --target x86_64-unknown-linux-musl --formats deb
cargo generate-rpm --target x86_64-unknown-linux-musl
```

## 约束

- 密码只经 FreeRDP 的 `/p:` 参数或 Windows 临时 `.rdp` 文件的 DPAPI 加密字段 `password 51:b:` 传递，不写日志；
  临时 `.rdp` 文件在 `mstsc.exe` 退出或出错时立即删除；`.vds` 解析错误只报行号。
- 平台代码用 `#[cfg]` 隔开：Windows 的子系统、`CREATE_NO_WINDOW` 和 `mstsc.rs`，macOS 的 `macos.rs` 和日志目录。
