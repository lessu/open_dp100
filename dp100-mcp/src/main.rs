//! MCP server (stdio) to control an Alientek DP100 power supply.

mod settings;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use open_dp100::{BasicInfo, BasicSet, OpenDP100, OpenDP100Error, OutputState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{Json, ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::{Deserialize, Serialize};
use settings::{Change, Limits, plan, taken, unit};

/// Below this the USB-C input is considered unpowered (the screen still works from USB-A).
const MIN_INPUT_MV: u16 = 4000;
/// Time for the output to settle, or for a protection to trip, before reporting.
const SETTLE: Duration = Duration::from_millis(300);
const MAX_LISTED_SAMPLES: usize = 600;

#[derive(Parser)]
#[command(version, about = "MCP server to control an Alientek DP100 power supply")]
struct Args {
    /// Which DP100 to control, when several are connected
    #[arg(long, default_value_t = 0)]
    device: usize,
    /// Refuse any output voltage above this, in volts
    #[arg(long, default_value_t = 30.0)]
    max_voltage: f64,
    /// Refuse any current limit above this, in amperes
    #[arg(long, default_value_t = 5.0)]
    max_current: f64,
}

#[derive(Clone)]
struct Server {
    device: usize,
    limits: Limits,
    /// Opened on first use and dropped on error, so the DP100 can be unplugged at will.
    handle: Arc<Mutex<Option<OpenDP100>>>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Status {
    /// Whether the output is switched on. It delivers nothing while `mode` is "off".
    output_enabled: bool,
    /// "constant_voltage", "constant_current" (the load is held at the current limit) or "off"
    mode: String,
    /// Protection that has tripped, or null
    protection: Option<String>,
    /// Whether the USB-C input is powered; without it the output cannot deliver anything
    input_powered: bool,
    input_v: f64,
    /// Highest output voltage possible with the present input
    max_output_v: f64,
    measured_v: f64,
    measured_a: f64,
    measured_w: f64,
    set_voltage_v: f64,
    set_current_limit_a: f64,
    ovp_v: f64,
    ocp_a: f64,
    temperature_c: f64,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct ConfigureRequest {
    /// Output voltage in volts
    voltage_v: Option<f64>,
    /// Current limit in amperes
    current_limit_a: Option<f64>,
    /// Over-voltage protection threshold in volts
    ovp_v: Option<f64>,
    /// Over-current protection threshold in amperes
    ocp_a: Option<f64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct OutputOnRequest {
    /// Voltage to apply, in volts
    voltage_v: f64,
    /// Current limit to apply, in amperes
    current_limit_a: f64,
}

#[derive(Deserialize, schemars::JsonSchema)]
struct MeasureRequest {
    /// How long to measure, in seconds (0.1 to 60)
    duration_s: f64,
    /// Time between samples in milliseconds (20 or more, default 100)
    interval_ms: Option<u64>,
    /// Also return every sample, up to 600 of them (default false)
    include_samples: Option<bool>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Measurement {
    sample_count: usize,
    duration_s: f64,
    voltage_v: Stats,
    current_a: Stats,
    power_w: Stats,
    energy_mwh: f64,
    /// Modes seen, in order of appearance
    modes: Vec<String>,
    /// Protections seen, in order of appearance
    protections: Vec<String>,
    samples: Option<Vec<Sample>>,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Stats {
    min: f64,
    avg: f64,
    max: f64,
}

#[derive(Clone, Copy, Serialize, schemars::JsonSchema)]
struct Sample {
    t_s: f64,
    v: f64,
    a: f64,
}

#[tool_router]
impl Server {
    #[tool(
        description = "Read the DP100: output state, measured voltage and current, set points, \
                       protections, input supply. Changes nothing.",
        annotations(read_only_hint = true)
    )]
    fn get_status(&self) -> Result<Json<Status>, String> {
        self.status().map(Json)
    }

    #[tool(
        description = "Sample the output for a while and return min/average/max of voltage, \
                       current and power, and the energy delivered. Changes nothing.",
        annotations(read_only_hint = true)
    )]
    async fn measure(
        &self,
        Parameters(request): Parameters<MeasureRequest>,
    ) -> Result<Json<Measurement>, String> {
        if !(0.1..=60.0).contains(&request.duration_s) {
            return Err("duration_s must be between 0.1 and 60".into());
        }
        let duration = Duration::from_secs_f64(request.duration_s);
        let interval = Duration::from_millis(request.interval_ms.unwrap_or(100));
        if interval < Duration::from_millis(20) {
            return Err("interval_ms must be 20 or more".into());
        }
        let listed = request.include_samples.unwrap_or(false);
        if listed && duration.as_millis() / interval.as_millis() >= MAX_LISTED_SAMPLES as u128 {
            return Err(format!(
                "more than {MAX_LISTED_SAMPLES} samples to list: use a longer interval_ms"
            ));
        }

        let (mut samples, mut modes, mut protections) = (Vec::new(), Vec::new(), Vec::new());
        let mut ticks = tokio::time::interval(interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let start = Instant::now();
        loop {
            // The device is free between samples: output_off works during a measurement.
            ticks.tick().await;
            let t = start.elapsed();
            if t > duration && !samples.is_empty() {
                break;
            }
            let info = self.with_device(|d| d.basic_info())?;
            samples.push(Sample {
                t_s: round(t.as_secs_f64()),
                v: unit(info.vout),
                a: unit(info.iout),
            });
            note(&mut modes, Some(mode(&info)));
            note(&mut protections, protection(&info));
        }
        Ok(Json(summarize(samples, listed, modes, protections)))
    }

    #[tool(
        description = "Change the voltage, current limit or protections without switching the \
                       output on or off. Values left out are kept. If the output is on, the \
                       change reaches the load immediately.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true)
    )]
    fn configure(
        &self,
        Parameters(request): Parameters<ConfigureRequest>,
    ) -> Result<Json<Status>, String> {
        self.apply(&Change {
            voltage: request.voltage_v,
            current: request.current_limit_a,
            ovp: request.ovp_v,
            ocp: request.ocp_a,
            output: None,
        })?;
        self.status().map(Json)
    }

    #[tool(
        description = "Set the voltage and current limit and switch the output ON, which powers \
                       whatever is wired to it. The output stays on until output_off, even \
                       after this server stops.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true)
    )]
    async fn output_on(
        &self,
        Parameters(request): Parameters<OutputOnRequest>,
    ) -> Result<Json<Status>, String> {
        let info = self.with_device(|d| d.basic_info())?;
        if info.vin < MIN_INPUT_MV {
            return Err(format!(
                "the USB-C input is not powered ({} V): plug in a USB-C charger first. \
                 The USB-A data cable does not feed the output.",
                unit(info.vin)
            ));
        }
        if request.voltage_v > unit(info.vo_max) {
            return Err(format!(
                "{} V is not possible with the present {} V input: {} V at most",
                request.voltage_v,
                unit(info.vin),
                unit(info.vo_max)
            ));
        }
        self.apply(&Change {
            voltage: Some(request.voltage_v),
            current: Some(request.current_limit_a),
            output: Some(true),
            ..Default::default()
        })?;
        tokio::time::sleep(SETTLE).await;
        self.status().map(Json)
    }

    #[tool(
        description = "Switch the output OFF. The set points are kept.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn output_off(&self) -> Result<Json<Status>, String> {
        // Not through plan(): switching off must work whatever the set points are.
        let mut set = self.with_device(|d| d.current_basic_set())?;
        set.state = OutputState::Off;
        self.write(&set)?;
        tokio::time::sleep(SETTLE).await;
        self.status().map(Json)
    }
}

#[tool_handler(
    name = "dp100",
    instructions = "Controls a real Alientek DP100 bench power supply (up to 30 V, 5 A). A wrong \
                    voltage can destroy what is wired to it: switch the output on, or change the \
                    voltage while it is on, only with values the user gave or agreed to, never \
                    guessed ones. Call get_status first. After output_on, check mode and \
                    protection: constant_current means the load wants more than the limit. \
                    Switch the output off when the work is done, unless the user wants it kept on."
)]
impl ServerHandler for Server {}

impl Server {
    fn status(&self) -> Result<Status, String> {
        let (info, set) = self.with_device(|d| Ok((d.basic_info()?, d.current_basic_set()?)))?;
        Ok(Status {
            output_enabled: set.state == OutputState::On,
            mode: mode(&info),
            protection: protection(&info),
            input_powered: info.vin >= MIN_INPUT_MV,
            input_v: unit(info.vin),
            max_output_v: unit(info.vo_max),
            measured_v: unit(info.vout),
            measured_a: unit(info.iout),
            measured_w: round(unit(info.vout) * unit(info.iout)),
            set_voltage_v: unit(set.vo_set),
            set_current_limit_a: unit(set.io_set),
            ovp_v: unit(set.ovp_set),
            ocp_a: unit(set.ocp_set),
            temperature_c: f64::from(info.temp1) / 10.0,
        })
    }

    fn apply(&self, change: &Change) -> Result<(), String> {
        let now = self.with_device(|d| d.current_basic_set())?;
        self.write(&plan(&now, change, &self.limits)?)
    }

    /// Writes the active settings and reads them back.
    fn write(&self, set: &BasicSet) -> Result<(), String> {
        let actual = self.with_device(|d| {
            d.update_basic_set(set, false)?;
            d.current_basic_set()
        })?;
        if !taken(set, &actual) {
            return Err(format!(
                "the DP100 did not take the settings: asked for {set:?}, it has {actual:?}"
            ));
        }
        Ok(())
    }

    fn with_device<T>(
        &self,
        run: impl Fn(&OpenDP100) -> Result<T, OpenDP100Error>,
    ) -> Result<T, String> {
        let mut handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(device) = handle.take()
            && let Ok(result) = run(&device)
        {
            *handle = Some(device);
            return Ok(result);
        }
        // First use, or the DP100 was unplugged since the last one. Every request can be
        // repeated safely, so try again on a fresh handle.
        let device = self.open()?;
        let result = run(&device).map_err(|e| format!("the DP100 did not answer properly ({e:?})"))?;
        *handle = Some(device);
        Ok(result)
    }

    fn open(&self) -> Result<OpenDP100, String> {
        let count = OpenDP100::device_count().map_err(|_| "cannot access USB HID devices")?;
        if self.device >= count {
            return Err(format!(
                "DP100 number {} not found ({count} connected): check the USB-A cable, and that \
                 the DP100 is in USBD mode (double-tap ◀ to switch)",
                self.device
            ));
        }
        OpenDP100::new(self.device).ok_or_else(|| {
            "the DP100 is connected but cannot be opened: on Linux, a udev rule must give \
             access to its /dev/hidraw node (see the README)"
                .into()
        })
    }
}

fn mode(info: &BasicInfo) -> String {
    match info.out_mode {
        0 => "constant_current".into(),
        1 => "constant_voltage".into(),
        // 130 is reported while the input is not powered
        2 | 130 => "off".into(),
        other => format!("unknown ({other})"),
    }
}

fn protection(info: &BasicInfo) -> Option<String> {
    let name = match info.work_st {
        0 => return None,
        1 => "over-voltage",
        2 => "over-current",
        3 => "over-power",
        4 => "over-temperature",
        5 => "reverse polarity",
        6 => "input under-voltage",
        other => return Some(format!("unknown ({other})")),
    };
    Some(name.into())
}

fn note(seen: &mut Vec<String>, value: Option<String>) {
    if let Some(value) = value
        && !seen.contains(&value)
    {
        seen.push(value);
    }
}

fn round(value: f64) -> f64 {
    (value * 1e4).round() / 1e4
}

fn summarize(
    samples: Vec<Sample>,
    listed: bool,
    modes: Vec<String>,
    protections: Vec<String>,
) -> Measurement {
    let stats = |of: fn(&Sample) -> f64| {
        let values = samples.iter().map(of);
        Stats {
            min: round(values.clone().fold(f64::INFINITY, f64::min)),
            avg: round(values.clone().sum::<f64>() / samples.len() as f64),
            max: round(values.fold(f64::NEG_INFINITY, f64::max)),
        }
    };
    let joules: f64 = samples
        .windows(2)
        .map(|w| (w[0].v * w[0].a + w[1].v * w[1].a) / 2.0 * (w[1].t_s - w[0].t_s))
        .sum();
    Measurement {
        sample_count: samples.len(),
        duration_s: samples.last().map_or(0.0, |s| s.t_s),
        voltage_v: stats(|s| s.v),
        current_a: stats(|s| s.a),
        power_w: stats(|s| s.v * s.a),
        energy_mwh: round(joules / 3.6),
        modes,
        protections,
        samples: listed.then_some(samples),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let server = Server {
        device: args.device,
        limits: Limits { max_voltage: args.max_voltage, max_current: args.max_current },
        handle: Arc::default(),
    };
    server.serve(rmcp::transport::stdio()).await?.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_up_a_measurement() {
        // 5 V, 1 A for 3.6 s is 18 J, 5 mWh
        let samples = (0..=36).map(|i| Sample { t_s: f64::from(i) / 10.0, v: 5.0, a: 1.0 });
        let m = summarize(samples.collect(), false, vec![], vec![]);
        assert_eq!((m.sample_count, m.duration_s, m.energy_mwh), (37, 3.6, 5.0));
        assert_eq!((m.power_w.min, m.power_w.avg, m.power_w.max), (5.0, 5.0, 5.0));
    }
}
