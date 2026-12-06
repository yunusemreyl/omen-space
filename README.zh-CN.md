<div align="center">
  <img src="images/omenspace.png" alt="OMEN Space Logo" width="110" />

  # OMEN Space

  **专为 HP OMEN、Victus 和 Transcend 笔记本电脑打造的原生 Linux 硬件控制中心。**  
  基于 **Rust** 与 **GTK4 + Libadwaita** 从零构建，带来近乎零开销的响应体验。

  <p>
    <a href="https://github.com/yunusemreyl/omen-space/releases/latest">
      <img src="https://img.shields.io/badge/%E7%89%88%E6%9C%AC-v2.7.0-e11d48?style=flat-square" alt="版本 v2.7.0" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/%E8%AE%B8%E5%8F%AF%E8%AF%81-GPL--3.0-10b981?style=flat-square" alt="许可证" />
    </a>
    <img src="https://img.shields.io/badge/%E8%AF%AD%E8%A8%80-Rust-f97316?style=flat-square" alt="Rust" />
    <img src="https://img.shields.io/badge/%E7%95%8C%E9%9D%A2-GTK4%20%2B%20Libadwaita-3b82f6?style=flat-square" alt="GTK4" />
  </p>

  <p>
    <a href="README.md">English</a> · <a href="README.tr.md">Türkçe</a> · <a href="README.es.md">Español</a> · <b>简体中文</b>
  </p>

  <br />
  <img src="images/perf.png" width="92%" alt="OMEN Space — 性能模式与固定遥测栏" />
</div>

---

## 概览

**OMEN Space** 使用约 3 MB 的原生 Rust 守护进程与流畅的 GTK4 桌面界面，替代臃肿的后台工具。通过特权 D-Bus 服务直接与 HP WMI/ACPI 接口、嵌入式控制器（EC）寄存器、Intel RAPL / MSR、AMD Ryzen SMU 以及 USB HID 灯效控制器通信。

| 模块 | 核心功能 |
| :--- | :--- |
| **性能与散热** | `Eco`、`Balanced` 与 `Performance` BIOS 温控模式；智能 `Auto` 散热、`Max` 全速模式、支持一键保存 **新建预设** 的独立 CPU & GPU 多点自定义风扇曲线、**交由 EC 控制**、风扇除尘模式以及无边框**底部固定遥测栏**（`CPU`、`GPU`、`RAM`、`NVMe`、`电池`）。 |
| **系统监控** | CPU 与 GPU 实时 60 秒 **功耗 / 温度 / 负载** 面积图、实时整机功耗与当前模式摘要条、分盘符存储占用（`NVMe`/`SSD`/`HDD`）、详细**电池与功耗**健康遥测以及固件信息（`OS`、`BIOS`、`EC`、`NVIDIA`）。 |
| **功耗与电池** | 支持滞回控制（`stop`/`start` 阈值、关机 `hold` 保护、单次 100% 旁路）的 HP WMI `0x2B` / 原生电池充电限制器、实时 Intel RAPL `PL1`/`PL2` 功耗墙、`TCC Offset`、MSR 降压（含 `UV_LOCK` 检测）、GPU Dynamic Boost（`cTGP`/`PPAB`）与 AMD Ryzen SMU 调校。 |
| **显卡切换（MUX 与 PRIME）** | 基于 BIOS `/sys/devices/platform/hp-wmi/gpu_mux_supported_modes` 的硬件级 **混合（Hybrid）**、**独显直连（Discrete）**、**Advanced Optimus** 与 **纯核显（Integrated）** 切换、实时显示输出路由、被动 `D3cold` 状态检测以及一键复制 Steam/应用 **PRIME Offload** 启动命令。 |
| **RGB 灯效工作室** | 支持 OMEN 4 分区、Victus 单区、机身灯条（Lightbar）、桌面 RGB 与 HID 单键 RGB（Darfon `0d62:54bf` / `0d62:30bf` + Primax `0xFF13` McuSDK2），具备守护进程同步预览、命名单键预设、物理灯位校准、EN/DE/TR-Q/IT 键盘布局选择与低延迟灯效动画。 |
| **快捷控制浮窗（默认 `Shift+F2`，可自定义）** | 原生 Libadwaita 悬浮面板，支持快捷键操作（`1–3`、`Q/W/E`）、多设备 evdev 热键监听，并与系统托盘及主界面实时同步遥测条。 |
| **统一设置中心** | 简洁的 **常规 \| 更新 \| 诊断** 分栏，提供一键生成 GitHub **完整系统信息导出**、OTA + `fwupd`（LVFS）更新检查、冲突服务检测、Feral GameMode 自动联动、单文件设置备份/恢复以及按应用自动切换配置。 |

---

## 安装

运行一键安装脚本即可自动检测发行版、安装构建依赖、编译工作区并注册 DKMS 内核驱动（`hp-wmi` 与 `hp-omen-extra`）：

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --stable
```

如需直接跟踪 `main` 分支的最新提交（canary）：

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --canary
```

<details>
<summary><b>手动构建、Arch Linux（PKGBUILD）、NixOS 与卸载</b></summary>

#### 手动安装（Ubuntu/Debian、Fedora、Arch、openSUSE）
```bash
git clone https://github.com/yunusemreyl/omen-space.git
cd omen-space
sudo ./setup.sh install
```

#### Arch Linux (`makepkg`)
```bash
git clone https://github.com/yunusemreyl/omen-space.git
cd omen-space
makepkg -si
```

#### NixOS (Flakes)
```bash
nix profile install github:yunusemreyl/omen-space
```

#### 更新或卸载
```bash
sudo ./setup.sh update      # 拉取最新更改、重新编译并安装
sudo ./setup.sh uninstall   # 干净移除守护进程、界面与 DKMS 模块
```
</details>

---

## 界面预览

<p align="center">
  <img src="images/monitor.png" width="49%" alt="系统监控" />
  <img src="images/undervolt.png" width="49%" alt="功耗与电池" />
</p>
<p align="center">
  <img src="images/mux.png" width="49%" alt="显卡切换 (MUX)" />
  <img src="images/keyboard.png" width="49%" alt="RGB 灯效工作室" />
</p>
<p align="center">
  <img src="images/appprofiles.png" width="49%" alt="应用配置管理器" />
  <img src="images/settings.png" width="49%" alt="设置中心" />
</p>

<details>
<summary><b>更多视图（快捷控制浮窗、更新、诊断与交互式 CLI）</b></summary>
<br />
<p align="center">
  <img src="images/updater.png" width="49%" alt="设置 — 更新" />
  <img src="images/diagnostic.png" width="49%" alt="设置 — 诊断" />
</p>
<p align="center">
  <img src="images/overlay.png" width="46%" alt="OMEN 快捷控制浮窗" />
  <img src="images/cli.png" width="49%" alt="交互式 CLI" />
</p>
</details>

---

## 架构

| 组件 | 职责 |
| :--- | :--- |
| **`omen-space-daemon`** | Root 系统服务（支持 `systemd` 与原生 `OpenRC`），通过 D-Bus（`org.hp.omen.*`）管理 WMI、ACPI、sysfs、EC、MSR/RAPL 与 HID 设备。 |
| **`omen-gui`** | 原生 GTK4 + Libadwaita 桌面应用，支持延迟页面初始化、界面缩放（`Ctrl+Shift++` / `-`）与即时多语言切换（**English**、**Türkçe**、**Español**、**简体中文**、**Italiano**）。 |
| **`omen-overlay`** | 轻量级快捷控制浮窗（默认 `Shift+F2`，可在设置中修改），与守护进程和主界面实时同步。 |
| **`omen-tray`** | StatusNotifierItem 系统托盘程序，用于快速切换性能模式及后台热键响应。 |
| **`omen-cli`** | 可脚本化的命令行工具与交互式 TUI（`omen-cli system info`、`omen-cli overlay toggle`、`omen-cli system check-update`）。 |
| **`hp-omen-extra`** | 自定义 DKMS 内核驱动包（`hp-wmi` + `hp-omen-extra`），支持 Secure Boot MOK 自动签名（`.ko.xz`/`.ko.zst`），提供风扇 PWM、温控模式、GPU TGP/PPAB 与 RGB 分区控制。 |

---

## v2.7.0 更新亮点

- **标准 `/sys/class/leds` 驱动迁移与后续优化（`#419`、`#442`、`#443`）：** 将 `hp-omen-extra` 的键盘与灯带 RGB 全面迁移至 `led-class-multicolor`（支持 12 ms WMI 合并写入），通过 `omen::kbd_backlight` 恢复 KDE/GNOME 键盘亮度滑块同步，保持 40 ms 动画帧率，修复单键背光 OMEN MAX 灯带控制，并为 `8D41` 启用单键 HID 路由（`#451`）。
- **意大利语（`Italiano (IT)`）本地化与 IT 键盘布局（`#454`）：** 由 [@has2903](https://github.com/has2903) 贡献完整的 `omen-gui` 与 `omen-overlay` 意大利语翻译及 RGB 工作室 `IT` 物理键位布局。
- **交互式自定义风扇曲线编辑（`#456`）：** 支持在性能页面与自定义预设编辑器中双击添加控制点（2–16 个）、右键删除控制点，以及在相邻温度点之间水平和垂直拖动（由 [@has2903](https://github.com/has2903) 贡献）。
- **分通道更新器（`#447`、`#449`）：** 在 `setup.sh`、`install.sh`、`omen-gui` 与 `omen-space-daemon` 中严格区分 `stable`（正式发行版标签）与 `canary`（`main` 提交）更新通道，从上游仓库拉取更新并保护本地标签。
- **RGB、独立显卡功耗、热键、图标与机型修复（`#444`、`#445`、`#446`、`#448`、`#450`、`#452`、`#453`）：** 每秒定期刷新静态单键颜色，修复关闭背光状态下切换灯效崩溃及桌面息屏后重启不亮问题，无客户端连接时跳过 NVML 轮询以维持 `D3cold` 休眠，屏蔽蓝牙 AVRCP 耳机 `KEY_PLAYCD`（`200`）误触发 OMEN 键，为 KDE/Breeze 添加 `Adwaita` 图标回退并替换无效图标名，修正灯带开关文案，并完成 OMEN 16 `8A4D` 主板认证。

---

## 历史版本：v2.6.4

- **`0 W` CPU PL1/PL2 与 `400 MHz` 锁频三层防护与自动恢复（`#435`、`#439`）：** 将 `8D40`、`8D3F`、`8EDF` 与 `8F21`（连同 `8D2F`/`8EDD`/`8EEC`/`8EEF`）排除出固件 `0x29 / 0x00` 默认功耗墙重置，移除启动初始化和 90 秒风扇保活中的 `0x29 / 0x00` 调用，新增 Intel `MSR_PKG_POWER_LIMIT`（`0x610`）崩溃自动回滚与锁存机制，并在守护进程中持续巡检 MSR 与 MMIO RAPL 域及对齐 `SetPowerLimits` 校验边界。
- **按硬件设备自适应的降压、`PL1`/`PL2` 与 `TCC Offset` 滑块范围（`#437`）：** 为 `boards.json` 中全部 105 款机型配置功耗限幅，结合主板档案、CPU 型号与实时 `intel-rapl` / `TCC Offset` / `k10temp` 遥测动态限定界面与守护进程范围（含 `PL1 <= PL2` 联动与 AMD `CO` 单位）。
- **简体中文界面（`#436`）与四语种 README（`#438`）：** 由 [@Lusty1455](https://github.com/Lusty1455) 贡献完整的 `omen-gui` 与 `omen-overlay` 简体中文翻译，并提供 **English / Türkçe / Español / 简体中文** 同步文档。
- **已验证 HyperX OMEN 16-ap1xxx（`8F21`，`#430`）与 `8D40` 更新：** 为 `8F21` 启用 `platform_profile`、GPU Dynamic Boost、双风扇 WMI、MUX 与四区 RGB，并完善 `8D40` MUX/RGB/`F.14` BIOS 档案。
- **标准 `/sys/class/leds` 键盘后端（`#419`、`#431`）、电池剩余时间估算、界面弹窗修复（`#432`）与 CLI RGB 修复（`#433`）：** 支持标准 `led-class-multicolor` 与 `uleds` 自动让位，新增充放电剩余时间估算、GUI `ToastOverlay` 与 Pango 转义修复及 `omen-cli rgb set-global` / `fetch` 参数修正。

---

## 文档与安全

- **[更新日志（Changelog）](CHANGELOG.md)** · **[安全政策](SECURITY.md)**
- **[架构图](docs/architecture.md)** · **[后端守护进程](docs/backend.md)** · **[内核驱动](docs/driver.md)** · **[图形界面](docs/gui.md)** · **[命令行工具](docs/cli.md)** · **[贡献指南](docs/CONTRIBUTING.md)**

---

## 致谢与许可证

基于 **GPL-3.0 许可证** 开源发布。

- **[yunusemreyl](https://github.com/yunusemreyl)** — 项目主开发者
- **[tuxov](https://github.com/tuxov)** — 内核模块负责人
- 社区贡献者：[@aloshy0](https://github.com/aloshy0)、[@henfiber](https://github.com/henfiber)、[@adrianatencia](https://github.com/adrianatencia)、[@CodesRahul96](https://github.com/CodesRahul96)、[@xcellsior](https://github.com/xcellsior)、[@TitoTFP](https://github.com/TitoTFP)、[@SafSaf0999](https://github.com/SafSaf0999)、[@yijean34-source](https://github.com/yijean34-source)、[@ManOfDiamond](https://github.com/ManOfDiamond)、[@ASPRNG-PRGMR](https://github.com/ASPRNG-PRGMR)、[@WoofahRayetCode](https://github.com/WoofahRayetCode)、[@ktarxhun](https://github.com/ktarxhun)、[@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov)、[@Megh-Rana](https://github.com/Megh-Rana)、[@GarsGeekGM](https://github.com/GarsGeekGM)、[@ShyVortex](https://github.com/ShyVortex)、[@CrosserGamer](https://github.com/CrosserGamer)、[@rayyanekaputra](https://github.com/rayyanekaputra)、[@darmovys](https://github.com/darmovys)、[@elsinoro](https://github.com/elsinoro)、[@NotPittan](https://github.com/NotPittan)、[@EttoreCSenatore](https://github.com/EttoreCSenatore)、[@Lusty1455](https://github.com/Lusty1455)、[@Alvaromarr](https://github.com/Alvaromarr)、[@corruptnova](https://github.com/corruptnova) 与 [@has2903](https://github.com/has2903)。

*免责声明：OMEN Space 是一个独立的开源项目，与 HP Inc. 无任何关联，亦未获得 HP Inc. 的认可。*
