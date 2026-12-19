//! One-shot Windows counters, explicitly requested by the interactive user.
//! Keep process identifiers out of reports, logs and service messages.
use serde::Deserialize;
use serde_json::{Value, json};
use wmi::WMIConnection;

#[derive(Deserialize)]
struct Engine {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "UtilizationPercentage")]
    busy: Option<u64>,
}

fn engine(row: Engine) -> Option<(u64, u32, String, String)> {
    let busy = row.busy.filter(|n| (1..=100).contains(n))?;
    let (pid, tail) = row.name.strip_prefix("pid_")?.split_once("_luid_")?;
    let pid = pid.parse::<u32>().ok().filter(|n| *n > 0)?;
    let (address, engine) = tail.split_once("_phys_")?;
    let (hi, lo) = address.split_once('_')?;
    let decode = |s: &str| {
        let s = s.strip_prefix("0x")?;
        if s.len() != 8 {
            return None;
        }
        u32::from_str_radix(s, 16).ok()
    };
    let luid = format!("{:08X}:{:08X}", decode(hi)?, decode(lo)?);
    let (_, kind) = engine.split_once("_engtype_")?;
    if kind.is_empty()
        || kind.len() > 32
        || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    Some((busy, pid, luid, kind.into()))
}

#[derive(Deserialize)]
struct Processor {
    #[serde(rename = "ProcessorFrequency")]
    mhz: Option<u32>,
    #[serde(rename = "PercentProcessorTime")]
    load: Option<u64>,
}
pub fn snapshot() -> Result<Value, Box<dyn std::error::Error>> {
    let wmi = WMIConnection::with_namespace_path("ROOT\\CIMV2")?;
    let cpu=wmi.raw_query::<Processor>("SELECT ProcessorFrequency, PercentProcessorTime FROM Win32_PerfFormattedData_Counters_ProcessorInformation WHERE Name='_Total'").ok().and_then(|v| v.into_iter().next());
    let engines=wmi.raw_query::<Engine>("SELECT Name, UtilizationPercentage FROM Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine").ok().map(|rows|{
        let mut active=rows.into_iter().filter_map(engine).collect::<Vec<_>>();
        active.sort_unstable_by(|a,b| b.0.cmp(&a.0));
        active.into_iter().take(12).map(|(busy,pid,luid,kind)|json!({"busy":busy,"pid":pid,"luid":luid,"kind":kind})).collect::<Vec<_>>()
    });
    Ok(
        json!({"mhz":cpu.as_ref().and_then(|c|c.mhz).filter(|n|*n!=0),
        "load":cpu.and_then(|c|c.load).filter(|n|*n<=100),"engines":engines}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wddm_match_keeps_luid_and_pid_without_summing_engines() {
        let sample = |part: &str, busy: Option<u64>| {
            engine(Engine {
                name: format!("pid_42_luid_{part}_phys_0_eng_3_engtype_Copy"),
                busy,
            })
        };
        let luid = "0x00000000_0x0000abba";
        assert_eq!(
            sample(luid, Some(12)),
            Some((12, 42, "00000000:0000ABBA".into(), "Copy".into()))
        );
        for value in [None, Some(0), Some(101)] {
            assert!(sample(luid, value).is_none());
        }
        assert!(sample("0x0_0x12", Some(2)).is_none());
    }
    #[test]
    #[ignore = "interactive Windows performance counters, may wake an adapter"]
    fn physical_windows_counters() {
        let data = snapshot().unwrap();
        assert!(data["mhz"].is_number() && data["load"].is_number());
        let rows = data["engines"].as_array().expect("WDDM counters");
        println!(
            "CPU {} MHz {}%, active engine rows {}",
            data["mhz"],
            data["load"],
            rows.len()
        );
    }
}
