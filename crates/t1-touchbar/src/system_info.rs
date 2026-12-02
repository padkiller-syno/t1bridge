//! System readings for the Touch Bar system meter and page: CPU load (with a
//! short history), CPU package temperature, fan speed, memory, battery and the
//! Radeon power level, power, temperature and load. Everything is read straight from `/proc` and `/sys`
//! once per second by the renderer: no helper process is spawned.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

/// Samples kept for the CPU history (one per second).
pub const HISTORY: usize = 48;

/// Battery reading, as GNOME shows it (charge relative to the current full capacity).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Battery {
    pub percent: u8,
    /// Power in tenths of a watt, into the battery when charging, out of it otherwise.
    pub deciwatts: u32,
    pub charging: bool,
    pub on_battery: bool,
}

/// Connection details read on demand by the provider (`net-state`): shown on the network page.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NetInfo {
    /// Wifi network name; empty when not on wifi.
    pub ssid: String,
    /// Wifi signal in percent.
    pub signal: Option<u8>,
    /// IPv4 address of the connected wifi or wired interface (no mask); empty when offline.
    pub ip: String,
    /// WireGuard connection (the active one, else the last used); empty when none is defined.
    pub vpn_name: String,
    pub vpn_active: bool,
}

/// One line, tab separated: `ssid  signal  ip  vpn name  vpn 0|1` (`provider net-state`).
#[must_use]
pub fn parse_net_info(output: &[u8]) -> NetInfo {
    let text = String::from_utf8_lossy(output);
    let mut fields = text.lines().next().unwrap_or("").split('\t');
    let mut next = || fields.next().unwrap_or("").trim().to_owned();
    let ssid = next();
    let signal = next().parse().ok();
    let ip = next();
    let vpn_name = next();
    let vpn_active = next() == "1";
    NetInfo { ssid, signal, ip, vpn_name, vpn_active }
}

/// Latest readings; fields are `None` when the source is missing or unreadable.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SystemInfo {
    /// CPU load in tenths of a percent (0..=1000), oldest first.
    pub cpu_history: VecDeque<u16>,
    pub temperature_c: Option<u16>,
    pub fan_rpm: Option<u32>,
    /// Used and total memory in MiB.
    pub memory_mib: Option<(u32, u32)>,
    pub battery: Option<Battery>,
    /// `power_dpm_force_performance_level` of the Radeon (`low`, `high`, `auto`…).
    pub gpu_level: Option<String>,
    /// Radeon power in tenths of a watt.
    pub gpu_deciwatts: Option<u32>,
    /// Radeon `edge` temperature in °C.
    pub gpu_temperature_c: Option<u16>,
    /// Radeon load (`gpu_busy_percent`, 0..=100).
    pub gpu_busy_percent: Option<u8>,
    /// Radeon VRAM used and total in MiB (`mem_info_vram_used` / `_total`).
    pub vram_mib: Option<(u32, u32)>,
    /// Network throughput of the physical interfaces in bytes per second (received, sent).
    pub network_bytes_per_second: Option<(u64, u64)>,
    /// Labels of the shortcuts page (focused application's first), filled when it opens.
    pub shortcuts: Vec<String>,
    /// Text of the notification banner while one shows, filled by the renderer.
    pub banner: Option<String>,
    /// Alert phase of the banner: 0 = steady accent, 1 = bright flash, 2 = dark flash (first seconds only).
    pub banner_flash: u8,
    /// Timer alarm phase: 0 = off, 1 = red flash, 2 = white flash.
    pub timer_alarm: u8,
    /// The last `HISTORY` throughput readings (received, sent), oldest first.
    pub net_history: VecDeque<(u64, u64)>,
    /// « Title — Artist » of the playing track (MPRIS), filled by the renderer.
    pub now_playing: Option<String>,
    /// Clipboard history, newest first (provider `clip-list`), filled by the renderer.
    pub clipboard: Vec<String>,
    /// Wifi, IP and VPN (provider `net-state`), filled by the renderer on the system pages.
    pub net: NetInfo,
    /// Plexamp state (provider `plex-state`), filled by the renderer on the player pages.
    pub player: crate::player::PlayerInfo,
    /// Track position shown, interpolated by the renderer between two polls (ms).
    pub player_position_ms: u64,
    /// Next appointment and weather (`t1-agenda`), filled by the renderer on the main page.
    pub agenda: crate::agenda::AgendaInfo,
}

impl SystemInfo {
    /// Latest CPU load in tenths of a percent.
    #[must_use]
    pub fn cpu(&self) -> Option<u16> {
        self.cpu_history.back().copied()
    }
}

/// Reads the sources found at start-up; cheap enough to call every second.
#[derive(Debug, Default)]
pub struct SystemSampler {
    previous_cpu: Option<CpuTimes>,
    /// Received and sent bytes at the previous reading, with its time.
    previous_network: Option<(u64, u64, std::time::Instant)>,
    temperature: Option<PathBuf>,
    fan: Option<PathBuf>,
    gpu_power: Option<PathBuf>,
    gpu_level: Option<PathBuf>,
    gpu_temperature: Option<PathBuf>,
    gpu_busy: Option<PathBuf>,
    /// `mem_info_vram_used` and `mem_info_vram_total` of the Radeon.
    gpu_vram: Option<(PathBuf, PathBuf)>,
    battery: Option<PathBuf>,
    /// Mains supply `online` attribute (`ADP1` on the T1, `macsmc-ac` on the T2).
    mains_online: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

impl SystemSampler {
    /// Locates the sensors once (hwmon numbering changes between boots).
    #[must_use]
    pub fn discover() -> Self {
        let mut sampler = Self::default();
        if let Ok(entries) = fs::read_dir("/sys/class/hwmon") {
            for entry in entries.flatten() {
                let dir = entry.path();
                let Ok(name) = fs::read_to_string(dir.join("name")) else {
                    continue;
                };
                match name.trim() {
                    "coretemp" => sampler.temperature = Some(dir.join("temp1_input")),
                    "applesmc" => sampler.fan = Some(dir.join("fan1_input")),
                    // T2 Macs (t2linux): fans through the SMC hwmon driver.
                    "macsmc_hwmon" if dir.join("fan1_input").exists() => {
                        sampler.fan = Some(dir.join("fan1_input"));
                    }
                    "amdgpu" => {
                        sampler.gpu_power = Some(dir.join("power1_input"));
                        sampler.gpu_temperature = Some(dir.join("temp1_input"));
                    }
                    _ => {}
                }
            }
        }
        let smc_fan = Path::new("/sys/devices/platform/applesmc.768/fan1_input");
        if sampler.fan.is_none() && smc_fan.exists() {
            sampler.fan = Some(smc_fan.to_path_buf());
        }
        if let Ok(entries) = fs::read_dir("/sys/class/drm") {
            for entry in entries.flatten() {
                let device = entry.path().join("device");
                let level = device.join("power_dpm_force_performance_level");
                let vendor = fs::read_to_string(device.join("vendor")).unwrap_or_default();
                if vendor.trim() == "0x1002" && level.exists() {
                    sampler.gpu_level = Some(level);
                    let busy = device.join("gpu_busy_percent");
                    sampler.gpu_busy = busy.exists().then_some(busy);
                    let (used, total) = (device.join("mem_info_vram_used"), device.join("mem_info_vram_total"));
                    sampler.gpu_vram = (used.exists() && total.exists()).then_some((used, total));
                    break;
                }
            }
        }
        // By type, not by name: `BAT0`/`ADP1` on the T1, `macsmc-battery`/`macsmc-ac` on the T2.
        if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
            let mut supplies: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            supplies.sort();
            for dir in supplies {
                let kind = fs::read_to_string(dir.join("type")).unwrap_or_default();
                let device_scope = fs::read_to_string(dir.join("scope"))
                    .is_ok_and(|scope| scope.trim() == "Device");
                match kind.trim() {
                    "Battery" if sampler.battery.is_none() && !device_scope => {
                        sampler.battery = Some(dir);
                    }
                    "Mains" if sampler.mains_online.is_none() => {
                        sampler.mains_online = Some(dir.join("online"));
                    }
                    _ => {}
                }
            }
        }
        sampler
    }

    /// Takes one reading into `info`; the first call only primes the CPU counters.
    ///
    /// `battery`: also read the battery. On the T1 every refresh of the ACPI battery
    /// costs ~160 embedded-controller interrupts (the kernel caches it one second):
    /// read only while the system page shows it, the last value is kept otherwise.
    pub fn sample(&mut self, info: &mut SystemInfo, battery: bool) {
        if let Some(times) = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|text| parse_proc_stat(&text))
        {
            if let Some(load) = self.previous_cpu.and_then(|previous| cpu_percent(previous, times)) {
                if info.cpu_history.len() == HISTORY {
                    info.cpu_history.pop_front();
                }
                info.cpu_history.push_back(load);
            }
            self.previous_cpu = Some(times);
        }
        info.temperature_c = self
            .temperature
            .as_deref()
            .and_then(read_number)
            .and_then(|milli| u16::try_from((milli + 500) / 1_000).ok());
        info.fan_rpm = self
            .fan
            .as_deref()
            .and_then(read_number)
            .and_then(|rpm| u32::try_from(rpm).ok());
        info.memory_mib = fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|text| parse_meminfo(&text));
        info.gpu_deciwatts = self
            .gpu_power
            .as_deref()
            .and_then(read_number)
            .and_then(|micro| u32::try_from((micro + 50_000) / 100_000).ok());
        info.gpu_level = self
            .gpu_level
            .as_deref()
            .and_then(|path| fs::read_to_string(path).ok())
            .map(|level| level.trim().to_owned());
        info.gpu_temperature_c = self
            .gpu_temperature
            .as_deref()
            .and_then(read_number)
            .and_then(|milli| u16::try_from((milli + 500) / 1_000).ok());
        info.gpu_busy_percent = self
            .gpu_busy
            .as_deref()
            .and_then(read_number)
            .and_then(|percent| u8::try_from(percent.clamp(0, 100)).ok());
        info.vram_mib = self.gpu_vram.as_ref().and_then(|(used, total)| {
            let mib = |path: &Path| read_number(path).and_then(|bytes| u32::try_from(bytes / 1_048_576).ok());
            Some((mib(used)?, mib(total)?)).filter(|(_, total)| *total > 0)
        });
        if battery {
            info.battery = self
                .battery
                .as_deref()
                .and_then(|dir| read_battery(dir, self.mains_online.as_deref()));
        }
        self.sample_network(info);
    }

    /// Throughput since the previous reading; the first call only primes the counters.
    fn sample_network(&mut self, info: &mut SystemInfo) {
        let Some((received, sent)) = fs::read_to_string("/proc/net/dev")
            .ok()
            .map(|text| parse_net_dev(&text, |name| Path::new("/sys/class/net").join(name).join("device").exists()))
        else {
            info.network_bytes_per_second = None;
            return;
        };
        let now = std::time::Instant::now();
        info.network_bytes_per_second = self.previous_network.and_then(|(previous_received, previous_sent, at)| {
            let millis = u64::try_from(now.duration_since(at).as_millis()).ok().filter(|ms| *ms > 0)?;
            let rate = |now: u64, before: u64| now.saturating_sub(before) * 1_000 / millis;
            Some((rate(received, previous_received), rate(sent, previous_sent)))
        });
        self.previous_network = Some((received, sent, now));
        if let Some(rate) = info.network_bytes_per_second {
            if info.net_history.len() == HISTORY {
                info.net_history.pop_front();
            }
            info.net_history.push_back(rate);
        }
    }
}

/// Sums received and sent bytes of the interfaces `physical` accepts in
/// `/proc/net/dev`; `t2_ncm` (the link to the T2 chip) and `lo` never count.
fn parse_net_dev(text: &str, physical: impl Fn(&str) -> bool) -> (u64, u64) {
    let mut total = (0_u64, 0_u64);
    for line in text.lines().skip(2) {
        let Some((name, counters)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name == "lo" || name == "t2_ncm" || !physical(name) {
            continue;
        }
        let fields: Vec<u64> = counters
            .split_ascii_whitespace()
            .map(|field| field.parse().unwrap_or(0))
            .collect();
        if let (Some(received), Some(sent)) = (fields.first(), fields.get(8)) {
            total.0 = total.0.saturating_add(*received);
            total.1 = total.1.saturating_add(*sent);
        }
    }
    total
}

fn read_number(path: &Path) -> Option<i64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_battery(dir: &Path, mains_online: Option<&Path>) -> Option<Battery> {
    let number = |name: &str| read_number(&dir.join(name));
    let status = fs::read_to_string(dir.join("status")).unwrap_or_default();
    let percent = match (number("charge_now"), number("charge_full")) {
        (Some(now), Some(full)) if full > 0 => (now * 100 + full / 2) / full,
        _ => number("capacity")?,
    };
    let deciwatts = match (number("current_now"), number("voltage_now")) {
        // µA × µV = 10⁻¹² W ; tenths of a watt = / 10¹¹
        (Some(current), Some(voltage)) => (current.unsigned_abs() as u128 * voltage.unsigned_abs() as u128
            + 50_000_000_000)
            / 100_000_000_000,
        _ => 0,
    };
    let online = mains_online
        .and_then(|path| fs::read_to_string(path).ok())
        .is_some_and(|text| text.trim() == "1");
    Some(Battery {
        percent: u8::try_from(percent.clamp(0, 100)).unwrap_or(100),
        deciwatts: u32::try_from(deciwatts).unwrap_or(u32::MAX),
        charging: status.trim() == "Charging",
        on_battery: !online,
    })
}

/// Aggregate `cpu` line of `/proc/stat`: idle (idle + iowait) and total jiffies.
fn parse_proc_stat(text: &str) -> Option<CpuTimes> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    let values: Vec<u64> = line
        .split_ascii_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if values.len() < 5 {
        return None;
    }
    Some(CpuTimes {
        idle: values[3] + values[4],
        total: values.iter().sum(),
    })
}

/// Load between two readings, in tenths of a percent.
fn cpu_percent(previous: CpuTimes, current: CpuTimes) -> Option<u16> {
    let total = current.total.checked_sub(previous.total)?;
    let idle = current.idle.checked_sub(previous.idle)?;
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle);
    u16::try_from((busy * 1_000 + total / 2) / total).ok()
}

/// Used (`MemTotal - MemAvailable`) and total memory, in MiB.
fn parse_meminfo(text: &str) -> Option<(u32, u32)> {
    let field = |name: &str| {
        text.lines()
            .find(|line| line.starts_with(name))?
            .split_ascii_whitespace()
            .nth(1)?
            .parse::<u64>()
            .ok()
    };
    let total = field("MemTotal:")?;
    let available = field("MemAvailable:")?;
    let mib = |kib: u64| u32::try_from(kib / 1_024).ok();
    Some((mib(total.saturating_sub(available))?, mib(total)?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn net_info_is_read_from_one_tab_separated_line() {
        let info = parse_net_info("Maison\t74\t192.168.1.155\twg-test\t1\n".as_bytes());
        assert_eq!(
            info,
            NetInfo {
                ssid: "Maison".to_owned(),
                signal: Some(74),
                ip: "192.168.1.155".to_owned(),
                vpn_name: "wg-test".to_owned(),
                vpn_active: true,
            }
        );
        // wired, no VPN defined: empty fields stay empty
        let wired = parse_net_info(b"\t\t10.0.0.5\t\t\n");
        assert_eq!(wired.ssid, "");
        assert_eq!(wired.signal, None);
        assert_eq!(wired.ip, "10.0.0.5");
        assert!(wired.vpn_name.is_empty() && !wired.vpn_active);
        assert_eq!(parse_net_info(b""), NetInfo::default());
    }

    use super::*;

    #[test]
    fn network_sums_physical_interfaces_without_lo_and_t2_ncm() {
        let text = "Inter-|   Receive |  Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes\n    lo: 500 5 0 0 0 0 0 0 500 5 0 0 0 0 0 0\nenx01: 1000 9 0 0 0 0 0 0 200 3 0 0 0 0 0 0\nwlp3s0: 30 1 0 0 0 0 0 0 7 1 0 0 0 0 0 0\nt2_ncm: 900 9 0 0 0 0 0 0 900 9 0 0 0 0 0 0\ndocker0: 50 1 0 0 0 0 0 0 50 1 0 0 0 0 0 0\n";
        assert_eq!(parse_net_dev(text, |name| name != "docker0"), (1_030, 207));
    }

    #[test]
    fn cpu_load_comes_from_the_aggregate_line_difference() {
        let first = parse_proc_stat("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 2 3 4\n").unwrap();
        let second = parse_proc_stat("cpu  150 0 150 750 150 0 0 0 0 0\n").unwrap();
        assert_eq!(first, CpuTimes { idle: 800, total: 1_000 });
        // 200 jiffies elapsed, 100 of them idle or iowait
        assert_eq!(cpu_percent(first, second), Some(500));
        assert_eq!(cpu_percent(second, first), None);
        assert_eq!(cpu_percent(first, first), None);
    }

    #[test]
    fn memory_use_is_total_minus_available() {
        let text = "MemTotal:       16000000 kB\nMemFree:  1 kB\nMemAvailable:    9856000 kB\n";
        assert_eq!(parse_meminfo(text), Some((6_000, 15_625)));
        assert_eq!(parse_meminfo("MemTotal: 5 kB\n"), None);
    }

    #[test]
    fn history_is_bounded() {
        let mut info = SystemInfo::default();
        for value in 0..200_u16 {
            if info.cpu_history.len() == HISTORY {
                info.cpu_history.pop_front();
            }
            info.cpu_history.push_back(value);
        }
        assert_eq!(info.cpu_history.len(), HISTORY);
        assert_eq!(info.cpu(), Some(199));
    }
}
