# Xbox Impulse Triggers for Vodka 0.9.2

## v1.0.1

打开地图和缩放时四马达静默。乘坐 RydeMe 或其他车辆时关闭扳机反馈，保留握把振动。升级前请先用 v1.0.0 的 uninstall.bat 卸载旧版，再安装新版。

Map and zoom screens mute all four motors. Passengers in RydeMe and other vehicles keep grip rumble with silent triggers. To upgrade, run the v1.0.0 uninstaller before installing v1.0.1.

## 中文

仅适用于 Windows x64 的原版 Vodka 0.9.2 和游戏零售版 1.0.2.1（b99f876b74d4a77f）。只连接一只支持扳机马达的 Xbox One / Series 手柄，使用 USB 或蓝牙，确保 Windows.Gaming.Input 与 XInput 0 号槽都能识别它。保留默认键鼠模块，设置 LARP_MNK=0 会使游戏状态检测失效，四马达保持静默。

- 两个握把和两个扳机独立输出。游戏的 PS5 自适应扳机指令转换为震动，模拟瞄准、击发、连射和约 70% 油门处的段落感。Xbox 扳机的机械阻力保持不变。
- 车辆反馈模型和脚本更新钩子移植自 [Darner](https://git.gtahub.st/TrustNo1/Darner.git) 的 `impulse.rs` 和 `scripthook.rs`。左扳机反馈刹车和 ABS，右扳机反馈打滑、漂移、升档及发动机受损。碰撞和落地时双侧震动。打开游戏地图、暂停或进入游戏菜单时四马达静默。

### 安装和卸载（无需 Rust）

1. 从 GitHub Releases 下载玩家 ZIP，完整解压到本地。关闭游戏、Vodka 和启动器。
2. 双击 install.bat。脚本依次查找当前目录、桌面 VODKA.lnk，找不到时输入完整安装目录。多套安装并存时，请把压缩包内容解压到目标 Vodka 目录再双击。
3. 校验通过后，脚本在 backups 下备份启动器配置，使用本机原版生成独立程序，并切换启动器路径。照常从启动器启动。保留解压文件供卸载使用。
4. 卸载前关闭上述程序，在相同位置双击 uninstall.bat。启动器仍指向本 Mod 时恢复最近的配置备份，缺少备份时切回 vodka.exe。恢复整份备份会覆盖安装后对启动器配置的修改。脚本删除 Mod 程序，保留原版、备份和游戏设置。

## English

For original Vodka 0.9.2 on Windows x64 with retail game build 1.0.2.1 (b99f876b74d4a77f). Connect one Xbox One or Series pad with impulse motors via USB or Bluetooth. Windows.Gaming.Input and XInput slot 0 must both detect it. Leave keyboard/mouse support at its default. LARP_MNK=0 prevents world detection and mutes all four motors.

- Independent grips and triggers. Native PS5 effects become vibration for aiming, firing, automatic fire and a throttle notch near 70%. Mechanical resistance stays unchanged.
- The vehicle feedback model and script update hook are adapted from [Darner](https://git.gtahub.st/TrustNo1/Darner.git) (`impulse.rs` and `scripthook.rs`). Braking and ABS use LT. Wheelspin, drift, upshifts and engine damage use RT. Impacts and landings use both. The game map, pause and menus mute all four motors.

### Install and remove without Rust

1. Extract the entire player ZIP from Releases. Close the game, Vodka and its launcher.
2. Run install.bat. It checks the current folder, then the desktop VODKA.lnk shortcut, then prompts for the full directory. With multiple installations, extract into the intended Vodka folder and run there.
3. The installer verifies the original, backs up launcher-config.json under backups, builds a separate executable locally and points the launcher to it. Launch normally. Keep the extracted kit.
4. Close all three programs and run uninstall.bat from the same location. If the launcher still selects this mod, it restores the latest full configuration backup (including reverting later launcher edits), falling back to vodka.exe when absent. It removes the mod executable and retains the original, backups and game settings.

## F10 → Controller → Xbox impulse triggers

即时生效，自动保存到 settings.ini。Changes apply immediately and save to settings.ini.

| Menu | settings.ini | 默认 / Default | 功能 / Effect |
| --- | --- | --- | --- |
| Xbox PS5 trigger sim | xbox_ps5_triggers | On | PS5 指令模拟 / Native PS5 effects |
| Xbox vehicle triggers | xbox_vehicle_triggers | On | 移植自 Darner 的车辆物理反馈 / Vehicle feedback ported from Darner |
| Xbox trigger gain | xbox_trigger_gain | 105% | 两类模拟强度 / Both simulated sources, 0–200% |
| Xbox grip gain | xbox_grip_gain | 125% | 握把强度 / Grip strength, 50–200% |
| Xbox grip curve | xbox_grip_curve | 0.70 | 越低越突出弱震动 / Lower boosts light rumble, 0.50–1.20 (1.00 linear) |

## SHA-256

- 原版 / Original vodka.exe `286FD48DE30C2EE1638CFD88CF37002E3E44A0B69317090CFB2F46845283426D`
- 合成版 / Patched vodka-0.9.2-xbox-triggers.exe `52A28F8B1A958A4F706EA22A78A4244510A84D2BB16332B15D406A69B3E7CF5C`

## 自行编译 / Build from source

安装 Git、Rust MSVC 和 Visual Studio 2022 C++ Build Tools（含 Windows SDK）。在本 Mod 仓库根目录打开 PowerShell。源码补丁已包含独立模块。
Install Git, Rust MSVC and Visual Studio 2022 C++ Build Tools with the Windows SDK. Run in PowerShell at this mod repository root. The patch includes the module.

```powershell
git clone https://git.gtahub.st/github/git.vodka.build--skuza--vodka.git Vodka-src
cd Vodka-src
git checkout --detach 330ec3044bb28214297d22537148ecd81efd78fd
git apply --check ../patches/vodka-0.9.2-xbox-triggers.patch
git apply ../patches/vodka-0.9.2-xbox-triggers.patch
cargo test -p larp-hle xbox_triggers
cargo test -p larp-hle settings::menu::catalog
cargo build --release -p larp --bin vodka
```

输出 / Output `target/release/vodka.exe`. 自编译结果的哈希可能不同。Local build hashes may differ. See NOTICE.md and LICENSE.
