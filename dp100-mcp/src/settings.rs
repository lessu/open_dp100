//! Turns requests in volts and amperes into checked device settings.

use open_dp100::{BasicSet, OutputState};

/// What the DP100 itself can do.
const RATED_VOLTAGE: f64 = 30.0;
const RATED_CURRENT: f64 = 5.0;
const RATED_OVP: f64 = 30.5;
const RATED_OCP: f64 = 5.05;

/// Highest set point the server accepts, chosen by the user on its command line.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_voltage: f64,
    pub max_current: f64,
}

/// Values to change; `None` keeps what the device has.
#[derive(Debug, Clone, Copy, Default)]
pub struct Change {
    pub voltage: Option<f64>,
    pub current: Option<f64>,
    pub ovp: Option<f64>,
    pub ocp: Option<f64>,
    pub output: Option<bool>,
}

/// Applies `change` to `now` and checks the result as a whole, so that a value which was
/// already on the device is held to the limits too.
pub fn plan(now: &BasicSet, change: &Change, limits: &Limits) -> Result<BasicSet, String> {
    let mut set = now.clone();
    if let Some(v) = change.voltage {
        set.vo_set = milli("voltage", v, RATED_VOLTAGE, "V")?;
    }
    if let Some(i) = change.current {
        set.io_set = milli("current limit", i, RATED_CURRENT, "A")?;
    }
    if let Some(v) = change.ovp {
        set.ovp_set = milli("over-voltage protection", v, RATED_OVP, "V")?;
    }
    if let Some(i) = change.ocp {
        set.ocp_set = milli("over-current protection", i, RATED_OCP, "A")?;
    }
    if let Some(on) = change.output {
        set.state = if on { OutputState::On } else { OutputState::Off };
    }

    let (voltage, current) = (unit(set.vo_set), unit(set.io_set));
    if voltage > limits.max_voltage {
        return Err(format!(
            "{voltage} V is above the {} V limit this server was started with (--max-voltage)",
            limits.max_voltage
        ));
    }
    if current > limits.max_current {
        return Err(format!(
            "{current} A is above the {} A limit this server was started with (--max-current)",
            limits.max_current
        ));
    }
    if set.vo_set > set.ovp_set {
        return Err(format!(
            "{voltage} V is above the over-voltage protection ({} V)",
            unit(set.ovp_set)
        ));
    }
    if set.io_set > set.ocp_set {
        return Err(format!(
            "{current} A is above the over-current protection ({} A)",
            unit(set.ocp_set)
        ));
    }
    Ok(set)
}

/// Whether the device took `wanted`. Its own resolution is 10 mV, so allow for rounding.
pub fn taken(wanted: &BasicSet, actual: &BasicSet) -> bool {
    let close = |a: u16, b: u16| a.abs_diff(b) <= 10;
    wanted.state == actual.state
        && close(wanted.vo_set, actual.vo_set)
        && close(wanted.io_set, actual.io_set)
        && close(wanted.ovp_set, actual.ovp_set)
        && close(wanted.ocp_set, actual.ocp_set)
}

/// mV to V, or mA to A.
pub fn unit(milli: u16) -> f64 {
    f64::from(milli) / 1000.0
}

fn milli(what: &str, value: f64, max: f64, unit: &str) -> Result<u16, String> {
    // Also false for NaN.
    if !(0.0..=max).contains(&value) {
        return Err(format!("{what} must be between 0 and {max} {unit}, got {value}"));
    }
    Ok((value * 1000.0).round() as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { max_voltage: 12.0, max_current: 2.0 };

    fn device() -> BasicSet {
        BasicSet {
            index: 0,
            state: OutputState::Off,
            vo_set: 1800,
            io_set: 100,
            ovp_set: 30500,
            ocp_set: 5050,
        }
    }

    #[test]
    fn keeps_what_is_not_changed() {
        let mut now = device();
        now.state = OutputState::On;
        let set = plan(&now, &Change { voltage: Some(3.3), ..Default::default() }, &LIMITS).unwrap();
        assert_eq!((set.vo_set, set.io_set, set.ovp_set, set.ocp_set), (3300, 100, 30500, 5050));
        assert_eq!(set.state, OutputState::On);
    }

    #[test]
    fn rounds_to_the_nearest_millivolt() {
        for mv in (0..=12000).step_by(10) {
            let change = Change { voltage: Some(f64::from(mv) / 1000.0), ..Default::default() };
            assert_eq!(plan(&device(), &change, &LIMITS).unwrap().vo_set, mv as u16);
        }
    }

    #[test]
    fn refuses_values_out_of_range() {
        for v in [-0.1, 12.01, 31.0, f64::NAN, f64::INFINITY] {
            let change = Change { voltage: Some(v), ..Default::default() };
            assert!(plan(&device(), &change, &LIMITS).is_err(), "{v} V accepted");
        }
        for i in [-0.1, 2.01, 6.0, f64::NAN] {
            let change = Change { current: Some(i), ..Default::default() };
            assert!(plan(&device(), &change, &LIMITS).is_err(), "{i} A accepted");
        }
    }

    #[test]
    fn refuses_to_enable_a_set_point_already_above_the_limits() {
        let mut now = device();
        now.vo_set = 20000;
        assert!(plan(&now, &Change { output: Some(true), ..Default::default() }, &LIMITS).is_err());
    }

    #[test]
    fn refuses_a_set_point_above_the_protections() {
        let change = Change { voltage: Some(5.0), ovp: Some(4.0), ..Default::default() };
        assert!(plan(&device(), &change, &LIMITS).is_err());
        let change = Change { current: Some(1.0), ocp: Some(0.5), ..Default::default() };
        assert!(plan(&device(), &change, &LIMITS).is_err());
    }

    #[test]
    fn notices_a_change_that_was_not_taken() {
        let mut on = device();
        on.state = OutputState::On;
        assert!(taken(&on, &on));
        assert!(!taken(&on, &device()));
    }
}
