//! Xbox impulse triggers via `Windows.Gaming.Input` (`LARP_XBOX_TRIGGERS`, on
//! unless `0`; Windows only).
//!
//! Combines two sources on Xbox One / Series controllers:
//! 1. The title's own trigger levels from `SetRumbleState` (works on any build).
//! 2. Vehicle telemetry feedback on build `1.0.2.1` (`b99f876b74d4a77f`), ported
//!    from Darner's `scripthook.rs` and `impulse.rs` (GPL-3.0):
//!    - left trigger: braking hum, 15 Hz ABS pulses under hard braking or slip;
//!    - right trigger: launch wheelspin, drift angle, upshift pulse, damaged
//!      engine shake;
//!    - both: impact and landing pulses.
//!
//! Driving all four motors (`LeftMotor`, `RightMotor`, `LeftTrigger`,
//! `RightTrigger`) through `Windows.Gaming.Input::Gamepad::SetVibration` every
//! 12 ms works even over Bluetooth when Windows exposes the pad to WGI.
//!
//! Environment switches:
//! - `LARP_XBOX_TRIGGERS=0`: disable WGI trigger output and leave grips on SDL/XInput.
//! - `LARP_XBOX_PS5_TRIGGERS=0`: disable PS5 adaptive-trigger simulation on Xbox triggers.
//! - `LARP_XBOX_VEHICLE_TRIGGERS=0`: disable Darner vehicle telemetry trigger feedback (keeps PS5 sim + title levels).
//! - `LARP_XBOX_TRIGGERS_GAIN=<0..2.5>`: scale vehicle/PS5 trigger feedback (default `1.05`; `0` keeps title levels only).
//! - `LARP_XBOX_GRIP_GAIN=<0..3.0>`: scale grip motors (default `1.25`).
//! - `LARP_XBOX_GRIP_CURVE=<0.3..2.0>`: exponent applied to grip motors before gain (`<1` lifts light rumbles; default `0.70`).
//! - `LARP_XBOX_TRIGGERS_TEST=1`: cycle all four motors every 12 s (LT, RT, both, grips, all, off).
//! - `LARP_XBOX_TRIGGERS_LOG=1`: log readings and motor levels once a second.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use larp_game::settings::ControllerOption;
use larp_loader::callhook::{self, Regs};

use super::feedback::Feedback;
use super::options;
use super::ps5_trigger::Trigger as Ps5Trigger;

/// First 16 hex digits of retail build 1.0.2.1's BLAKE3 hash.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// Script update entry (`rcx` = thread collection) and expected prologue:
/// `push r15; push r14; push rsi; push rdi; push rbp; push rbx; sub rsp, 0x28`.
const UPDATE_ALL: usize = 0x4f6_77a0;
const UPDATE_ALL_PROLOGUE: [u8; 12] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Native {
    rva: usize,
    hash: u64,
}

const PLAYER_PED_ID: Native = Native { rva: 0x450_4480, hash: 0x6471_f11f_f69d_8a77 };
const GET_VEHICLE_PED_IS_IN: Native = Native { rva: 0x4bf_5050, hash: 0xe5d1_5782_9f6b_52fe };
const GET_ENTITY_SPEED: Native = Native { rva: 0x3c0_a900, hash: 0x5acc_207e_0494_5aef };
const GET_ENTITY_SPEED_VECTOR: Native = Native { rva: 0x3c0_a880, hash: 0x95be_623a_0d24_f67e };
const IS_ENTITY_IN_AIR: Native = Native { rva: 0x3c0_ded0, hash: 0xb68d_ff49_7791_c813 };
const GET_VEHICLE_ENGINE_HEALTH: Native = Native { rva: 0x4a8_65d0, hash: 0xbc4d_df7e_6f24_0053 };

const NATIVES: [Native; 6] = [
    PLAYER_PED_ID,
    GET_VEHICLE_PED_IS_IN,
    GET_ENTITY_SPEED,
    GET_ENTITY_SPEED_VECTOR,
    IS_ENTITY_IN_AIR,
    GET_VEHICLE_ENGINE_HEALTH,
];

/// Output period (~83 Hz) and how often to re-scan for a single Xbox pad.
const OUTPUT: Duration = Duration::from_millis(12);
const LOOK_FOR_PAD: Duration = Duration::from_secs(2);
const TAU: f32 = std::f32::consts::TAU;

static STARTED: AtomicBool = AtomicBool::new(false);
static DRIVING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);
static SCRIPT_BASE: AtomicUsize = AtomicUsize::new(0);
static SCRIPT_AFTER: AtomicUsize = AtomicUsize::new(0);

/// Vehicle telemetry trigger levels (f32 bits).
static VEHICLE_LT: AtomicU32 = AtomicU32::new(0);
static VEHICLE_RT: AtomicU32 = AtomicU32::new(0);
/// Title's raw trigger levels from `SetRumbleState` (f32 bits).
static TITLE_LT: AtomicU32 = AtomicU32::new(0);
static TITLE_RT: AtomicU32 = AtomicU32::new(0);
/// Packed grip speeds (low << 16 | high) from Vodka's rumble router for slot 0.
static GRIP: AtomicU32 = AtomicU32::new(0);
/// Feedback generation captured when `TITLE_LT` / `TITLE_RT` were last written.
static TRIGGER_GEN: AtomicU32 = AtomicU32::new(u32::MAX);
static LOGGED: AtomicU64 = AtomicU64::new(0);
/// Latest native PS5 adaptive trigger effects forwarded by `playstation::capture`
/// (`[0]` = L2/LT, `[1]` = R2/RT).
static PS5_EFFECTS: Mutex<[Ps5Trigger; 2]> = Mutex::new([Ps5Trigger::Off; 2]);

thread_local! {
    static RETURNS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static ENGINE: RefCell<Engine> = RefCell::new(Engine::default());
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

pub(super) fn enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| env("LARP_XBOX_TRIGGERS").is_none_or(|v| v != "0"));
    *ON
}

fn ps5_sim_enabled() -> bool {
    if let Some(v) = options::chosen(ControllerOption::XboxPs5Triggers) {
        return v != 0.0;
    }
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| env("LARP_XBOX_PS5_TRIGGERS").is_none_or(|v| v != "0"));
    *ON
}

fn vehicle_sim_enabled() -> bool {
    if let Some(v) = options::chosen(ControllerOption::XboxVehicleTriggers) {
        return v != 0.0;
    }
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| env("LARP_XBOX_VEHICLE_TRIGGERS").is_none_or(|v| v != "0"));
    *ON
}

/// True while the Xbox WGI path wants `playstation::capture` to forward the
/// title's native PS5 trigger effects (aiming, weapons, vehicle notch, etc.).
pub(super) fn wants_ps5_effects() -> bool {
    enabled() && ps5_sim_enabled() && DRIVING.load(Ordering::Acquire)
}

/// Receives a decoded native PS5 trigger effect (`target`: 2 = L2/LT, 3 = R2/RT).
pub(super) fn set_ps5_effect(target: u32, effect: Ps5Trigger, feedback: Feedback) {
    if !wants_ps5_effects() || !feedback.allows() {
        return;
    }
    let idx = match target {
        2 => 0,
        3 => 1,
        _ => return,
    };
    let mut effects = PS5_EFFECTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    effects[idx] = effect;
}

fn test_mode() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| env("LARP_XBOX_TRIGGERS_TEST").is_some_and(|v| v == "1"));
    *ON
}

fn log_wanted() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| env("LARP_XBOX_TRIGGERS_LOG").is_some_and(|v| v == "1"));
    *ON
}

fn gain() -> f32 {
    if let Some(v) = options::chosen(ControllerOption::XboxTriggerGain) {
        return v.clamp(0.0, 2.5);
    }
    static GAIN: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        env("LARP_XBOX_TRIGGERS_GAIN")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|g| g.is_finite())
            .map_or(1.05, |g| g.clamp(0.0, 2.5))
    });
    *GAIN
}

fn grip_gain() -> f32 {
    if let Some(v) = options::chosen(ControllerOption::XboxGripGain) {
        return v.clamp(0.0, 3.0);
    }
    static GAIN: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        env("LARP_XBOX_GRIP_GAIN")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|g| g.is_finite())
            .map_or(1.25, |g| g.clamp(0.0, 3.0))
    });
    *GAIN
}

fn grip_curve() -> f32 {
    if let Some(v) = options::chosen(ControllerOption::XboxGripCurve) {
        return v.clamp(0.3, 2.0);
    }
    static CURVE: std::sync::LazyLock<f32> = std::sync::LazyLock::new(|| {
        env("LARP_XBOX_GRIP_CURVE")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|c| c.is_finite())
            .map_or(0.70, |c| c.clamp(0.3, 2.0))
    });
    *CURVE
}

fn shape_grip(v: f32) -> f32 {
    if v <= 0.0 || !v.is_finite() {
        return 0.0;
    }
    (v.clamp(0.0, 1.0).powf(grip_curve()) * grip_gain()).clamp(0.0, 1.0)
}

fn start_time() -> Instant {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    *START
}

fn now_ms() -> u64 {
    start_time().elapsed().as_millis() as u64
}

fn load_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn f32_low(word: u64) -> f32 {
    f32::from_bits(word as u32)
}

/// True while WGI owns all four motors of host slot 0.
pub(super) fn takes_slot(slot: usize) -> bool {
    slot == 0 && DRIVING.load(Ordering::Acquire)
}

/// Stores the latest grip motor speeds for slot 0.
pub(super) fn set_grip(slot: usize, low: u16, high: u16) {
    if slot == 0 {
        GRIP.store((u32::from(low) << 16) | u32::from(high), Ordering::Relaxed);
    }
}

/// Stores the title's latest trigger motor levels (0.0..=1.0).
pub(super) fn set_triggers(feedback: Feedback, left: f32, right: f32) {
    if !enabled() || !feedback.enabled() {
        clear_triggers();
        return;
    }
    let current = Feedback::current();
    if current != feedback {
        clear_triggers();
        return;
    }
    TITLE_LT.store(left.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    TITLE_RT.store(right.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    TRIGGER_GEN.store(current.raw() | 1, Ordering::Release);
}

/// Clears queued trigger levels (used when muted or shutting down).
pub(super) fn clear_triggers() {
    TITLE_LT.store(0, Ordering::Relaxed);
    TITLE_RT.store(0, Ordering::Relaxed);
    VEHICLE_LT.store(0, Ordering::Relaxed);
    VEHICLE_RT.store(0, Ordering::Relaxed);
    GRIP.store(0, Ordering::Relaxed);
    TRIGGER_GEN.store(u32::MAX, Ordering::Release);
    *PS5_EFFECTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = [Ps5Trigger::Off; 2];
}

/// Starts the WGI output thread and, on build 1.0.2.1, hooks the script update
/// for vehicle telemetry feedback.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub(super) unsafe fn install(hash: &str, base: usize) {
    if !cfg!(windows) || !enabled() {
        if cfg!(windows) {
            tracing::info!("xbox impulse triggers: off (LARP_XBOX_TRIGGERS=0)");
        }
        return;
    }
    start_thread();
    if base == 0 {
        return;
    }
    if !hash.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::info!(
            "xbox impulse triggers: title trigger levels only (vehicle feedback targets build 1.0.2.1)"
        );
        return;
    }
    if HOOKED.load(Ordering::Acquire) {
        return;
    }
    // Check every native's guard hash before patching the script update entry.
    let size = crate::runtime::image_size(base);
    let ok = NATIVES.iter().all(|n| {
        // SAFETY: `stub_hash` bounds reads to `[base, base + size)`.
        let found = unsafe { stub_hash(base, size, base + n.rva) };
        if found != Some(n.hash) {
            tracing::warn!(
                rva = format_args!("{:#x}", n.rva),
                hash = format_args!("{:#x}", n.hash),
                "xbox impulse triggers: script function hash mismatch; vehicle feedback disabled"
            );
        }
        found == Some(n.hash)
    });
    if !ok {
        return;
    }
    let stub = match callhook::after_stub(script_updated) {
        Ok(stub) => stub,
        Err(err) => {
            tracing::warn!(%err, "xbox impulse triggers: after_stub failed; vehicle feedback disabled");
            return;
        }
    };
    SCRIPT_AFTER.store(stub, Ordering::Relaxed);
    SCRIPT_BASE.store(base, Ordering::Release);
    // SAFETY: caller guarantees no title threads run yet; `hook_entry` verifies prologue.
    match unsafe { callhook::hook_entry(base + UPDATE_ALL, &UPDATE_ALL_PROLOGUE, script_updating) } {
        Ok(()) => {
            HOOKED.store(true, Ordering::Release);
            tracing::info!("xbox impulse triggers: vehicle feedback hooked on script update");
        }
        Err(err) => {
            tracing::warn!(%err, "xbox impulse triggers: failed to hook script update; title levels only");
        }
    }
}

fn start_thread() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    STOP.store(false, Ordering::Release);
    let _ = start_time();
    if let Err(err) = std::thread::Builder::new()
        .name("xbox impulse triggers".into())
        .spawn(output_loop)
    {
        STARTED.store(false, Ordering::Release);
        tracing::warn!(%err, "xbox impulse triggers: failed to start output thread");
    } else {
        tracing::info!(
            "xbox impulse triggers: Windows.Gaming.Input monitor started (LARP_XBOX_TRIGGERS=0 disables)"
        );
    }
}

/// Stops all four motors and signals the output thread to exit.
pub(super) fn stop() {
    clear_triggers();
    STOP.store(true, Ordering::Release);
    if DRIVING.swap(false, Ordering::AcqRel) {
        stop_pad();
    }
}

/// Extracts the hash loaded by a script function's argument-count guard.
///
/// # Safety
/// `[base, base + size)` is the mapped image.
unsafe fn stub_hash(base: usize, size: usize, at: usize) -> Option<u64> {
    let end = base.checked_add(size)?;
    let read = |from: usize, len: usize| -> Option<&[u8]> {
        // SAFETY: bounded to the mapped image.
        (from >= base && from.checked_add(len)? <= end)
            .then(|| unsafe { std::slice::from_raw_parts(from as *const u8, len) })
    };
    let code = read(at, 64)?;
    let guard = (0..code.len() - 10).find(|&i| code[i..i + 4] == [0x83, 0x79, 0x10, 0x00])?;
    let mut target = None;
    for j in guard + 4..(guard + 16).min(code.len() - 1) {
        if code[j] == 0x78 {
            target = Some((at + j + 2).wrapping_add_signed(isize::from(code[j + 1] as i8)));
            break;
        }
        if j + 6 <= code.len() && code[j] == 0x0f && code[j + 1] == 0x88 {
            let rel = i32::from_le_bytes([code[j + 2], code[j + 3], code[j + 4], code[j + 5]]);
            target = Some((at + j + 6).wrapping_add_signed(rel as isize));
            break;
        }
    }
    let branch = read(target?, 26)?;
    (0..16)
        .find(|&j| branch[j] == 0x48 && (0xb8..=0xbf).contains(&branch[j + 1]))
        .map(|j| u64::from_le_bytes(branch[j + 2..j + 10].try_into().unwrap()))
        .filter(|&h| h != 0)
}

unsafe extern "C" fn script_updating(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers and stack return slot.
    let regs = unsafe { &mut *regs };
    RETURNS.with(|r| r.borrow_mut().push(regs.ret));
    regs.ret = SCRIPT_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn script_updated(_rax: u64, slot: *mut u64) {
    let Some(ret) = RETURNS.with(|r| r.borrow_mut().pop()) else {
        panic!("xbox impulse triggers: script update return address lost");
    };
    // SAFETY: after-stub return-address slot on the stack.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(script_tick);
}

#[repr(C, align(16))]
struct Context {
    args_at: *mut u64,
    ret_at: *mut u64,
    count: i32,
    reserved: u32,
    _pad: u64,
    args: [u64; 32],
    ret: [u64; 4],
}

const _: () = {
    assert!(std::mem::offset_of!(Context, count) == 0x10);
    assert!(std::mem::offset_of!(Context, args) == 0x20);
    assert!(std::mem::offset_of!(Context, ret) == 0x120);
};

/// # Safety
/// Must run on the title's script thread with `native` validated in [`install`].
unsafe fn call_native(native: Native, args: &[u64]) -> [u64; 4] {
    let mut c = Context {
        args_at: std::ptr::null_mut(),
        ret_at: std::ptr::null_mut(),
        count: args.len().min(32) as i32,
        reserved: 0,
        _pad: 0,
        args: [0; 32],
        ret: [0; 4],
    };
    let n = args.len().min(32);
    c.args[..n].copy_from_slice(&args[..n]);
    c.args_at = c.args.as_mut_ptr();
    c.ret_at = c.ret.as_mut_ptr();
    let handler: extern "system" fn(*mut Context) =
        // SAFETY: validated script function entry in build 1.0.2.1.
        unsafe { std::mem::transmute(SCRIPT_BASE.load(Ordering::Acquire) + native.rva) };
    handler(&mut c);
    c.ret
}

// Read seat data on the script thread only. A suspended script must
// not leave a driving pulse active while the player zooms the map.
static TRIGGERS_BLOCKED: AtomicBool = AtomicBool::new(true);
static LAST_GAMEPLAY: AtomicU64 = AtomicU64::new(0);

fn gameplay() -> bool {
    crate::vehicle::in_world() && crate::mouselook::pad_gameplay()
}

fn allow_seat(seat: crate::vehicle::Seat, in_vehicle: bool) -> bool {
    use crate::vehicle::Seat;
    match seat {
        Seat::Driver | Seat::BoatDriver | Seat::AircraftPilot => in_vehicle,
        Seat::None => !in_vehicle,
        Seat::Passenger | Seat::DronePilot => false,
    }
}

fn fresh_gameplay(playing: bool, age_ms: u64) -> bool {
    playing && age_ms < 250
}

fn script_tick() {
    if !HOOKED.load(Ordering::Acquire)
        || !DRIVING.load(Ordering::Acquire)
        || test_mode()
        || !gameplay()
    {
        TRIGGERS_BLOCKED.store(true, Ordering::Release);
        ENGINE.with(|e| e.borrow_mut().reset());
        VEHICLE_LT.store(0, Ordering::Relaxed);
        VEHICLE_RT.store(0, Ordering::Relaxed);
        return;
    }
    if !Feedback::current().enabled() {
        ENGINE.with(|e| e.borrow_mut().reset());
        VEHICLE_LT.store(0, Ordering::Relaxed);
        VEHICLE_RT.store(0, Ordering::Relaxed);
        return;
    }
    // SAFETY: on the script thread after its update; all six natives passed hash checks.
    let sample = unsafe {
        let ped = call_native(PLAYER_PED_ID, &[]);
        if ped[0] == 0 && ped[1] == 0 {
            None
        } else {
            let vehicle = call_native(GET_VEHICLE_PED_IS_IN, &[ped[0], ped[1], 0]);
            if vehicle[0] == 0 && vehicle[1] == 0 {
                Some(Sample::default())
            } else {
                let v = [vehicle[0], vehicle[1]];
                let speed = f32_low(call_native(GET_ENTITY_SPEED, &v)[0]);
                let air = call_native(IS_ENTITY_IN_AIR, &v)[0] & 0xff != 0;
                let health = f32_low(call_native(GET_VEHICLE_ENGINE_HEALTH, &v)[0]);
                let local = call_native(GET_ENTITY_SPEED_VECTOR, &[v[0], v[1], 1]);
                let (brake, throttle) = pad_triggers();
                Some(Sample {
                    valid: true,
                    airborne: air,
                    speed,
                    local: [f32_low(local[0]), f32_low(local[0] >> 32), f32_low(local[1])],
                    engine_health: if health > 1.0 { health / 1000.0 } else { health },
                    throttle,
                    brake,
                    now_ms: now_ms(),
                })
            }
        }
    };
    let allowed = sample.as_ref().is_some_and(|s| allow_seat(crate::vehicle::seat(), s.valid));
    TRIGGERS_BLOCKED.store(!allowed, Ordering::Release);
    LAST_GAMEPLAY.store(now_ms(), Ordering::Release);
    let sample = sample.filter(|_| allowed && vehicle_sim_enabled()).unwrap_or_default();
    let config = Config::with_gain(gain());
    let (lt, rt) = ENGINE.with(|e| e.borrow_mut().update(&sample, &config));
    VEHICLE_LT.store(lt.to_bits(), Ordering::Relaxed);
    VEHICLE_RT.store(rt.to_bits(), Ordering::Relaxed);
    if log_wanted() {
        let now = now_ms();
        if now >= LOGGED.load(Ordering::Relaxed) + 1000 {
            LOGGED.store(now, Ordering::Relaxed);
            tracing::info!(
                in_vehicle = sample.valid,
                speed = sample.speed,
                air = sample.airborne,
                health = sample.engine_health,
                throttle = sample.throttle,
                brake = sample.brake,
                local = ?sample.local,
                vehicle = ?(lt, rt),
                title = ?(load_f32(&TITLE_LT), load_f32(&TITLE_RT)),
                "xbox impulse triggers: readings"
            );
        }
    }
}

#[cfg(windows)]
fn pad_triggers() -> (f32, f32) {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
    // SAFETY: plain out struct.
    if unsafe { XInputGetState(0, &mut state) } != 0 {
        return (0.0, 0.0);
    }
    (
        f32::from(state.Gamepad.bLeftTrigger) / 255.0,
        f32::from(state.Gamepad.bRightTrigger) / 255.0,
    )
}

#[cfg(not(windows))]
fn pad_triggers() -> (f32, f32) {
    (0.0, 0.0)
}

#[cfg(windows)]
fn find_pad() -> Option<windows::Gaming::Input::Gamepad> {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    let slots: Vec<u32> = (0..4u32)
        .filter(|&s| {
            let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
            // SAFETY: plain out struct.
            unsafe { XInputGetState(s, &mut state) == 0 }
        })
        .collect();
    if slots != [0] {
        return None;
    }
    let pads = windows::Gaming::Input::Gamepad::Gamepads().ok()?;
    if pads.Size().ok()? != 1 {
        return None;
    }
    pads.GetAt(0).ok()
}

#[cfg(windows)]
fn stop_pad() {
    use windows::Gaming::Input::GamepadVibration;
    if let Some(p) = find_pad() {
        let _ = p.SetVibration(GamepadVibration {
            LeftMotor: 0.0,
            RightMotor: 0.0,
            LeftTrigger: 0.0,
            RightTrigger: 0.0,
        });
    }
}

#[cfg(not(windows))]
fn stop_pad() {}

#[cfg(windows)]
fn output_loop() {
    use windows::Gaming::Input::GamepadVibration;
    let mut pad: Option<windows::Gaming::Input::Gamepad> = None;
    let mut ps5_sim = [Ps5Channel::default(); 2];
    let mut last_tick = Instant::now();
    let mut looked = Instant::now()
        .checked_sub(LOOK_FOR_PAD)
        .unwrap_or_else(Instant::now);
    let mut said_waiting = false;
    let off = GamepadVibration {
        LeftMotor: 0.0,
        RightMotor: 0.0,
        LeftTrigger: 0.0,
        RightTrigger: 0.0,
    };
    while !STOP.load(Ordering::Acquire) {
        std::thread::sleep(OUTPUT);
        if looked.elapsed() >= LOOK_FOR_PAD {
            looked = Instant::now();
            let found = find_pad();
            match (&pad, &found) {
                (None, Some(_)) => {
                    tracing::info!(
                        "xbox impulse triggers: single Xbox pad detected; driving all four motors via Windows.Gaming.Input"
                    );
                    said_waiting = false;
                }
                (Some(old), None) => {
                    let _ = old.SetVibration(off);
                    tracing::info!(
                        "xbox impulse triggers: single Xbox pad gone; returning grips to SDL/XInput"
                    );
                }
                _ => {}
            }
            if found.is_none() && pad.is_none() && !said_waiting {
                said_waiting = true;
                tracing::debug!(
                    "xbox impulse triggers: waiting for exactly one Xbox pad exposed by both XInput slot 0 and Windows.Gaming.Input"
                );
            }
            pad = found;
            DRIVING.store(pad.is_some(), Ordering::Release);
        }
        let Some(p) = &pad else { continue };
        let dt = last_tick.elapsed().as_secs_f32().clamp(0.001, 0.1);
        last_tick = Instant::now();
        let (low, high, lt, rt) = if test_mode() {
            test_levels(now_ms())
        } else {
            let now = Feedback::current();
            let hooked = HOOKED.load(Ordering::Acquire);
            let age = now_ms().saturating_sub(LAST_GAMEPLAY.load(Ordering::Acquire));
            if !now.enabled() || !fresh_gameplay(gameplay(), if hooked { age } else { 0 }) {
                ps5_sim[0].reset();
                ps5_sim[1].reset();
                (0.0, 0.0, 0.0, 0.0)
            } else {
                let grip = GRIP.load(Ordering::Relaxed);
                let low = shape_grip(f32::from((grip >> 16) as u16) / 65535.0);
                let high = shape_grip(f32::from(grip as u16) / 65535.0);
                if hooked && TRIGGERS_BLOCKED.load(Ordering::Acquire) {
                    ps5_sim[0].reset();
                    ps5_sim[1].reset();
                    (low, high, 0.0, 0.0)
                } else {
                    let trig_ok = TRIGGER_GEN.load(Ordering::Acquire) == (now.raw() | 1);
                    let (t_lt, t_rt) = if trig_ok {
                        (load_f32(&TITLE_LT), load_f32(&TITLE_RT))
                    } else {
                        (0.0, 0.0)
                    };
                    let (v_lt, v_rt, p_lt, p_rt) = {
                        let (p_lt, p_rt) = if ps5_sim_enabled() {
                            let [eff_l, eff_r] = *PS5_EFFECTS
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let (pull_l, pull_r) = pad_triggers();
                            let now_t = now_ms();
                            let g = gain();
                            (
                                (ps5_sim[0].update(eff_l, pull_l, now_t, dt) * g).clamp(0.0, 1.0),
                                (ps5_sim[1].update(eff_r, pull_r, now_t, dt) * g).clamp(0.0, 1.0),
                            )
                        } else {
                            (0.0, 0.0)
                        };
                        let (v_lt, v_rt) = if vehicle_sim_enabled() {
                            (load_f32(&VEHICLE_LT), load_f32(&VEHICLE_RT))
                        } else {
                            (0.0, 0.0)
                        };
                        (v_lt, v_rt, p_lt, p_rt)
                    };
                    (
                        low,
                        high,
                        v_lt.max(p_lt).max(t_lt),
                        v_rt.max(p_rt).max(t_rt),
                    )
                }
            }
        };
        let _ = p.SetVibration(GamepadVibration {
            LeftMotor: f64::from(low.clamp(0.0, 1.0)),
            RightMotor: f64::from(high.clamp(0.0, 1.0)),
            LeftTrigger: f64::from(lt.clamp(0.0, 1.0)),
            RightTrigger: f64::from(rt.clamp(0.0, 1.0)),
        });
    }
    if let Some(old) = pad {
        let _ = old.SetVibration(off);
    }
    DRIVING.store(false, Ordering::Release);
}

#[cfg(not(windows))]
fn output_loop() {}

fn test_levels(now: u64) -> (f32, f32, f32, f32) {
    match now % 12_000 {
        0..2_000 => (0.0, 0.0, 1.0, 0.0),
        2_000..4_000 => (0.0, 0.0, 0.0, 1.0),
        4_000..6_000 => (0.0, 0.0, 1.0, 1.0),
        6_000..8_000 => (0.5, 0.5, 0.0, 0.0),
        8_000..10_000 => (1.0, 1.0, 1.0, 1.0),
        _ => (0.0, 0.0, 0.0, 0.0),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    valid: bool,
    airborne: bool,
    speed: f32,
    local: [f32; 3],
    engine_health: f32,
    throttle: f32,
    brake: f32,
    now_ms: u64,
}

#[derive(Clone, Copy, Debug)]
struct Config {
    gain: f32,
    brake_gain: f32,
    abs_freq_hz: f32,
    abs_min_brake: f32,
    abs_gain: f32,
    abs_min_decel: f32,
    abs_min_slip_deg: f32,
    launch_min_throttle: f32,
    launch_gain: f32,
    launch_min_speed: f32,
    launch_max_speed: f32,
    drift_min_angle: f32,
    drift_gain: f32,
    drift_min_speed: f32,
    shift_gain: f32,
    damage_gain: f32,
    impact_gain: f32,
    landing_gain: f32,
    motor_floor: f32,
    max_trigger: f32,
}

impl Config {
    fn with_gain(gain: f32) -> Self {
        Self {
            gain,
            brake_gain: 0.14,
            abs_freq_hz: 15.0,
            abs_min_brake: 0.55,
            abs_gain: 0.25,
            abs_min_decel: 3.0,
            abs_min_slip_deg: 6.0,
            launch_min_throttle: 0.75,
            launch_gain: 0.45,
            launch_min_speed: 1.0,
            launch_max_speed: 22.0,
            drift_min_angle: 8.0,
            drift_gain: 0.55,
            drift_min_speed: 8.0,
            shift_gain: 0.28,
            damage_gain: 0.22,
            impact_gain: 0.60,
            landing_gain: 0.55,
            motor_floor: 0.08,
            max_trigger: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Pulse {
    start: u64,
    end: u64,
    strength: f32,
}

impl Pulse {
    fn at(&self, now: u64) -> f32 {
        if self.end <= self.start || now >= self.end {
            return 0.0;
        }
        let t = (now.saturating_sub(self.start)) as f32 / (self.end - self.start) as f32;
        self.strength * (1.0 - t.clamp(0.0, 1.0))
    }

    fn start(now: u64, ms: u64, strength: f32) -> Self {
        Self { start: now, end: now + ms, strength }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Engine {
    have_prev: bool,
    prev_ms: u64,
    prev_speed: f32,
    prev_forward: f32,
    prev_vertical: f32,
    a_long: f32,
    was_air: bool,
    prev_gear: u32,
    abs_phase: f32,
    damage_phase: f32,
    shift: Pulse,
    impact: Pulse,
    landing: Pulse,
}

fn gear_for_speed(speed: f32) -> u32 {
    match speed {
        s if s < 5.0 => 1,
        s if s < 12.0 => 2,
        s if s < 22.0 => 3,
        s if s < 35.0 => 4,
        _ => 5,
    }
}

impl Engine {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn update(&mut self, s: &Sample, c: &Config) -> (f32, f32) {
        if !s.valid {
            self.reset();
            return (0.0, 0.0);
        }
        let [lateral, forward, vertical] = s.local;
        if !self.have_prev {
            *self = Self {
                have_prev: true,
                prev_ms: s.now_ms,
                prev_speed: s.speed,
                prev_forward: forward,
                prev_vertical: vertical,
                was_air: s.airborne,
                prev_gear: gear_for_speed(s.speed),
                ..Self::default()
            };
            return (0.0, 0.0);
        }
        let mut dt = s.now_ms.saturating_sub(self.prev_ms) as f32 / 1000.0;
        if dt <= 0.0001 || dt > 0.15 {
            dt = 1.0 / 60.0;
        }
        self.prev_ms = s.now_ms;

        let speed = s.speed.max(0.0);
        let slip = lateral.abs().atan2(forward.abs().max(2.5)).to_degrees();
        let raw_long = (forward - self.prev_forward) / dt;
        self.a_long += (raw_long.clamp(-60.0, 60.0) - self.a_long) * 0.25;

        let drop = self.prev_speed - speed;
        if !s.airborne && drop > 5.0 {
            self.impact = Pulse::start(s.now_ms, 250, c.impact_gain * (drop / 20.0).clamp(0.3, 1.0));
        }
        if self.was_air && !s.airborne {
            self.landing = Pulse::start(
                s.now_ms,
                180,
                c.landing_gain * (self.prev_vertical.abs() / 15.0).clamp(0.2, 1.0),
            );
        }
        let gear = gear_for_speed(speed);
        if gear > self.prev_gear && s.throttle > 0.25 {
            self.shift = Pulse::start(s.now_ms, 120, c.shift_gain * s.throttle);
        }
        self.prev_gear = gear;

        let throttle = s.throttle.clamp(0.0, 1.0);
        let brake = s.brake.clamp(0.0, 1.0);

        let mut lt = 0.0f32;
        if !s.airborne && brake > 0.18 && speed > 3.0 {
            lt = c.brake_gain * brake;
        }
        let abs = !s.airborne
            && brake > c.abs_min_brake
            && speed > 3.0
            && (self.a_long < -c.abs_min_decel || slip > c.abs_min_slip_deg);
        if abs {
            self.abs_phase += TAU * c.abs_freq_hz.max(1.0) * dt;
            if self.abs_phase > TAU {
                self.abs_phase -= TAU;
            }
            lt = lt.max(c.abs_gain * brake * (0.5 + 0.5 * self.abs_phase.sin()));
        }

        let mut rt = 0.0f32;
        if !s.airborne
            && throttle > c.launch_min_throttle
            && speed >= c.launch_min_speed
            && speed < c.launch_max_speed
            && self.a_long > 1.0
        {
            rt = rt.max(c.launch_gain * throttle * ((self.a_long - 1.0) / 5.0).clamp(0.0, 1.0));
        }
        if !s.airborne && speed > c.drift_min_speed && slip > c.drift_min_angle {
            let angle = ((slip - c.drift_min_angle) / (35.0 - c.drift_min_angle).max(1.0)).clamp(0.0, 1.0);
            rt = rt.max(c.drift_gain * angle * (speed / 15.0).clamp(0.0, 1.0));
        }
        if s.engine_health < 0.4 && throttle > 0.1 {
            self.damage_phase += TAU * 9.0 * dt;
            if self.damage_phase > TAU {
                self.damage_phase -= TAU;
            }
            rt = rt.max(
                c.damage_gain * ((0.4 - s.engine_health) / 0.4) * throttle * (0.5 + 0.5 * self.damage_phase.sin()),
            );
        }
        rt = rt.max(self.shift.at(s.now_ms));
        let both = self.impact.at(s.now_ms).max(self.landing.at(s.now_ms));
        lt = lt.max(both);
        rt = rt.max(both);

        self.prev_speed = speed;
        self.prev_forward = forward;
        self.prev_vertical = vertical;
        self.was_air = s.airborne;
        (shape(lt, c), shape(rt, c))
    }
}

fn shape(v: f32, c: &Config) -> f32 {
    if v.is_nan() || v <= 0.0 || c.gain <= 0.0 {
        return 0.0;
    }
    let v = v * c.gain;
    if v < 0.02 {
        return 0.0;
    }
    v.max(c.motor_floor).clamp(0.0, c.max_trigger)
}

/// Translates the title's native PS5 adaptive trigger effects into Xbox
/// impulse trigger motor feedback (resistance hum, weapon break-point pulse,
/// zone notch pulse, and frequency-modulated vibration).
#[derive(Clone, Copy, Debug, Default)]
struct Ps5Channel {
    prev_pull: f32,
    prev_zone_level: u8,
    phase: f32,
    pulse: Pulse,
}

impl Ps5Channel {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn update(&mut self, effect: Ps5Trigger, pull: f32, now_ms: u64, dt: f32) -> f32 {
        let pull = pull.clamp(0.0, 1.0);
        let prev = self.prev_pull;
        self.prev_pull = pull;

        let mut out = match effect {
            Ps5Trigger::Off => {
                self.prev_zone_level = 0;
                self.phase = 0.0;
                0.0
            }
            Ps5Trigger::Feedback { position, strength } => {
                self.prev_zone_level = 0;
                let start = (f32::from(position.min(9)) / 10.0).max(0.05);
                if pull >= start && strength > 0 {
                    let depth = ((pull - start) / (1.0 - start).max(0.1)).clamp(0.0, 1.0);
                    let s = f32::from(strength.min(8)) / 8.0;
                    // Gentle sustained hum that deepens with trigger pull (e.g. aiming LT).
                    s * 0.22 * (0.45 + 0.55 * depth)
                } else {
                    0.0
                }
            }
            Ps5Trigger::Weapon { start, end, strength } => {
                self.prev_zone_level = 0;
                let s_pos = f32::from(start.min(8)) / 10.0;
                let e_pos = f32::from(end.clamp(start.saturating_add(1), 9)) / 10.0;
                let s = f32::from(strength.min(8)) / 8.0;
                // Trigger break-point snap when crossing `end`.
                if prev < e_pos && pull >= e_pos && strength > 0 {
                    self.pulse = Pulse::start(now_ms, 85, (0.30 + 0.35 * s).min(0.75));
                }
                if pull >= s_pos && pull < e_pos && strength > 0 {
                    // Wall tension before the break point.
                    0.15 * s
                } else {
                    0.0
                }
            }
            Ps5Trigger::Vibration { position, amplitude, frequency } => {
                self.prev_zone_level = 0;
                let start = (f32::from(position.min(9)) / 10.0).max(0.04);
                if pull >= start && amplitude > 0 {
                    let freq = f32::from(frequency.clamp(6, 45));
                    self.phase = (self.phase + TAU * freq * dt) % TAU;
                    let amp = (f32::from(amplitude.min(8)) / 8.0) * 0.45;
                    amp * (0.35 + 0.65 * (0.5 + 0.5 * self.phase.sin()))
                } else {
                    0.0
                }
            }
            Ps5Trigger::MultiFeedback(zones) => {
                let zone = ((pull * 10.0).floor() as usize).min(9);
                let level = if pull >= 0.05 { zones[zone].min(8) } else { 0 };
                // Subtle tactile bump when entering a higher-resistance zone (e.g. 70% throttle notch).
                if level > self.prev_zone_level && level >= 2 {
                    let s = f32::from(level) / 8.0;
                    self.pulse = Pulse::start(now_ms, 50, (0.14 + 0.16 * s).min(0.32));
                }
                self.prev_zone_level = level;
                if level > 0 {
                    (f32::from(level) / 8.0) * 0.20
                } else {
                    0.0
                }
            }
            Ps5Trigger::MultiVibration { frequency, amplitudes } => {
                self.prev_zone_level = 0;
                let zone = ((pull * 10.0).floor() as usize).min(9);
                let amp_u8 = if pull >= 0.04 { amplitudes[zone].min(8) } else { 0 };
                if amp_u8 > 0 {
                    let freq = f32::from(frequency.clamp(6, 45));
                    self.phase = (self.phase + TAU * freq * dt) % TAU;
                    let amp = (f32::from(amp_u8) / 8.0) * 0.45;
                    amp * (0.35 + 0.65 * (0.5 + 0.5 * self.phase.sin()))
                } else {
                    0.0
                }
            }
            Ps5Trigger::Slope { start, end, start_strength, end_strength } => {
                self.prev_zone_level = 0;
                let s_pos = (f32::from(start.min(8)) / 10.0).max(0.05);
                let e_pos = f32::from(end.clamp(start.saturating_add(1), 9)) / 10.0;
                if pull >= s_pos {
                    let t = ((pull - s_pos) / (e_pos - s_pos).max(0.1)).clamp(0.0, 1.0);
                    let s0 = f32::from(start_strength.min(8)) / 8.0;
                    let s1 = f32::from(end_strength.min(8)) / 8.0;
                    (s0 + (s1 - s0) * t) * 0.24
                } else {
                    0.0
                }
            }
        };

        out = out.max(self.pulse.at(now_ms));
        if out < 0.02 {
            0.0
        } else {
            out.clamp(0.0, 1.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passenger_and_transitions_are_silent() {
        use crate::vehicle::Seat;
        for occupied in [true, false] {
            assert!(!allow_seat(Seat::Passenger, occupied));
            assert_eq!(allow_seat(Seat::Driver, occupied), occupied);
            assert_eq!(allow_seat(Seat::None, occupied), !occupied);
        }
    }

    #[test]
    fn map_and_stale_script_stop_feedback() {
        assert!(!fresh_gameplay(false, 0));
        assert!(!fresh_gameplay(true, 250));
        assert!(fresh_gameplay(true, 20));
    }

    #[test]
    fn ps5_weapon_and_feedback_simulate_triggers() {
        let mut ch = Ps5Channel::default();
        // Aiming feedback: idle before position, hums once pulled past.
        let aim = Ps5Trigger::Feedback { position: 2, strength: 6 };
        assert_eq!(ch.update(aim, 0.1, 0, 0.012), 0.0);
        assert!(ch.update(aim, 0.8, 12, 0.012) > 0.1);

        // Weapon trigger: wall hum in [0.2, 0.6), snap pulse when crossing 0.6.
        let mut gun = Ps5Channel::default();
        let w = Ps5Trigger::Weapon { start: 2, end: 6, strength: 8 };
        let wall = gun.update(w, 0.4, 0, 0.012);
        assert!(wall > 0.05 && wall < 0.25);
        let snap = gun.update(w, 0.7, 12, 0.012);
        assert!(snap > 0.5, "expected break-point pulse, got {snap}");

        // Throttle 70% notch via MultiFeedback.
        let mut notch = Ps5Channel::default();
        let mut zones = [0u8; 10];
        zones[7] = 6;
        let mf = Ps5Trigger::MultiFeedback(zones);
        assert_eq!(notch.update(mf, 0.5, 0, 0.012), 0.0);
        assert!(notch.update(mf, 0.75, 12, 0.012) > 0.2);
    }

    fn car(ms: u64, speed: f32, forward: f32, lateral: f32, throttle: f32, brake: f32) -> Sample {
        Sample {
            valid: true,
            airborne: false,
            speed,
            local: [lateral, forward, 0.0],
            engine_health: 1.0,
            throttle,
            brake,
            now_ms: ms,
        }
    }

    #[test]
    fn braking_and_abs_drive_left_trigger() {
        let mut e = Engine::default();
        let c = Config::with_gain(1.0);
        let mut peak = (0.0f32, 0.0f32);
        for i in 0..30 {
            let s = car(i * 16, 20.0 - i as f32 * 0.12, 20.0 - i as f32 * 0.12, 0.0, 0.0, 1.0);
            let (l, r) = e.update(&s, &c);
            peak = (peak.0.max(l), peak.1.max(r));
        }
        assert!(peak.0 > 0.2, "left trigger peak {peak:?}");
        assert_eq!(peak.1, 0.0);
    }

    #[test]
    fn launch_and_drift_drive_right_trigger() {
        let mut e = Engine::default();
        let c = Config::with_gain(1.0);
        let mut peak = (0.0f32, 0.0f32);
        for i in 0..30 {
            let s = car(i * 16, 10.0 + i as f32 * 0.1, 10.0 + i as f32 * 0.1, 6.0, 1.0, 0.0);
            let (l, r) = e.update(&s, &c);
            peak = (peak.0.max(l), peak.1.max(r));
        }
        assert!(peak.1 > 0.2, "right trigger peak {peak:?}");
        assert_eq!(peak.0, 0.0);
    }

    #[test]
    fn test_cycle_covers_every_motor() {
        assert_eq!(test_levels(0), (0.0, 0.0, 1.0, 0.0));
        assert_eq!(test_levels(2_000), (0.0, 0.0, 0.0, 1.0));
        assert_eq!(test_levels(4_000), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(test_levels(6_000), (0.5, 0.5, 0.0, 0.0));
        assert_eq!(test_levels(8_000), (1.0, 1.0, 1.0, 1.0));
        assert_eq!(test_levels(10_000), (0.0, 0.0, 0.0, 0.0));
    }
}
