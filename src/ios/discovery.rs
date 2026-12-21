use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;

use super::IosDevice;

/// Parses `xcrun simctl list devices booted -j`.
pub fn parse_simctl_booted_json(output: &str) -> Vec<IosDevice> {
    let Ok(root) = serde_json::from_str::<Value>(output) else {
        return Vec::new();
    };
    let Some(runtimes) = root.get("devices").and_then(|d| d.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (runtime, arr) in runtimes {
        let ios_version = parse_sim_runtime_version(runtime);
        let Some(devices) = arr.as_array() else {
            continue;
        };
        for d in devices {
            if d.get("state").and_then(|s| s.as_str()) != Some("Booted") {
                continue;
            }
            if d.get("isAvailable").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            let Some(udid) = d.get("udid").and_then(|s| s.as_str()) else {
                continue;
            };
            let name = d
                .get("name")
                .and_then(|s| s.as_str())
                .unwrap_or("iPhone Simulator");
            let device_type = d
                .get("deviceTypeIdentifier")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let model = device_type
                .strip_prefix("com.apple.CoreSimulator.SimDeviceType.")
                .map(|s| s.replace('-', " "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| name.to_owned());
            let (w, h, scale) =
                model_display_spec(&format!("{name} {model}")).unwrap_or((1179, 2556, 3.0));
            out.push(IosDevice {
                udid: udid.to_owned(),
                name: name.to_owned(),
                model,
                ios_version: ios_version.clone(),
                connection: "Simulator".to_owned(),
                is_simulator: true,
                width: w,
                height: h,
                scale,
                pairing_state: Some("paired".to_owned()),
            });
        }
    }
    out
}

fn parse_sim_runtime_version(runtime: &str) -> String {
    if let Some(rest) = runtime.strip_prefix("com.apple.CoreSimulator.SimRuntime.") {
        let ver = rest.strip_prefix("iOS-").unwrap_or(rest);
        return ver.replace('-', ".");
    }
    runtime.to_owned()
}

/// Parses `xcrun devicectl list devices --json-output <file>`, keeping physical iOS/iPadOS devices.
pub fn parse_devicectl_json(output: &str) -> Vec<IosDevice> {
    let Ok(root) = serde_json::from_str::<Value>(output) else {
        return Vec::new();
    };
    let Some(devices) = root
        .pointer("/result/devices")
        .or_else(|| root.get("devices"))
        .and_then(|d| d.as_array())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in devices {
        let hw = d
            .pointer("/properties/hardware")
            .or_else(|| d.get("hardwareProperties"));
        let Some(hw) = hw else { continue };
        let fidelity = hw
            .get("fidelity")
            .or_else(|| hw.get("reality"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if fidelity.eq_ignore_ascii_case("simulated")
            || d.get("visibilityClass").and_then(|v| v.as_str()) == Some("simulators")
        {
            continue;
        }
        let platform = hw
            .get("osPlatform")
            .or_else(|| hw.get("platform"))
            .and_then(|v| v.as_str())
            .unwrap_or("iOS");
        let family = hw
            .get("productFamily")
            .or_else(|| hw.get("deviceType"))
            .and_then(|v| v.as_str())
            .unwrap_or("iPhone");
        if !platform.contains("iOS")
            && !family.contains("iPhone")
            && !family.contains("iPad")
            && !platform.contains("xrOS")
            && !platform.contains("visionOS")
        {
            continue;
        }
        let Some(udid) = hw
            .get("udid")
            .or_else(|| d.get("identifier"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let name = d
            .pointer("/properties/state/name")
            .or_else(|| d.pointer("/deviceProperties/name"))
            .and_then(|v| v.as_str())
            .unwrap_or(family);
        let marketing = hw
            .get("marketingName")
            .and_then(|v| v.as_str())
            .unwrap_or(family);
        let product_type = hw.get("productType").and_then(|v| v.as_str()).unwrap_or("");
        let model = if product_type.is_empty() {
            marketing.to_owned()
        } else {
            format!("{marketing} ({product_type})")
        };
        let ios_version = d
            .pointer("/properties/software/osVersionNumber/stringValue")
            .or_else(|| d.pointer("/deviceProperties/osVersionNumber"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let conn = d
            .pointer("/properties/connection")
            .or_else(|| d.get("connectionProperties"));
        let transport = conn
            .and_then(|c| c.get("transportType"))
            .and_then(|v| v.as_str())
            .unwrap_or("USB");
        let connection = if transport.eq_ignore_ascii_case("sameMachine") {
            "USB".to_owned()
        } else {
            transport.to_owned()
        };
        let pairing = conn
            .and_then(|c| c.get("pairingState"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let (w, h, scale) =
            model_display_spec(&format!("{marketing} {product_type}")).unwrap_or((1179, 2556, 3.0));
        out.push(IosDevice {
            udid: udid.to_owned(),
            name: name.to_owned(),
            model,
            ios_version: ios_version.to_owned(),
            connection,
            is_simulator: false,
            width: w,
            height: h,
            scale,
            pairing_state: pairing,
        });
    }
    out
}

/// Known native portrait resolution (pixels) and UIKit scale factor for Apple devices.
pub fn model_display_spec(model: &str) -> Option<(u32, u32, f64)> {
    let m = model.to_ascii_lowercase();
    let spec = if m.contains("18 pro max")
        || m.contains("17 pro max")
        || m.contains("16 pro max")
        || m.contains("iphone17,1")
        || m.contains("iphone18,2")
        || m.contains("iphone19,3")
    {
        (1320, 2868, 3.0)
    } else if m.contains("18 pro")
        || m.contains("iphone19,2")
        || m.contains("17 pro")
        || m.contains("iphone18,1")
        || m.contains("iphone18,3")
        || m.contains("iphone 17")
        || m.contains("16 pro")
        || m.contains("iphone17,2")
    {
        (1206, 2622, 3.0)
    } else if m.contains("15 pro max") || m.contains("iphone16,2") {
        (1290, 2796, 3.0)
    } else if m.contains("15 plus")
        || m.contains("14 plus")
        || m.contains("15 pro")
        || m.contains("14 pro")
    {
        (1179, 2556, 3.0)
    } else if m.contains("16 plus")
        || m.contains("15")
        || m.contains("14")
        || m.contains("17e")
        || m.contains("16e")
    {
        (1170, 2532, 3.0)
    } else if m.contains("air") && m.contains("iphone") {
        (1260, 2736, 3.0)
    } else if m.contains("13 pro max") || m.contains("12 pro max") || m.contains("14 plus") {
        (1284, 2778, 3.0)
    } else if m.contains("13 pro")
        || m.contains("12 pro")
        || m.contains("13")
        || m.contains("12")
        || m.contains("11 pro")
        || m.contains("xs")
        || m.contains(" x ")
    {
        (1170, 2532, 3.0)
    } else if m.contains("11") || m.contains("xr") {
        (828, 1792, 2.0)
    } else if m.contains("mini") && m.contains("iphone") {
        (1080, 2340, 3.0)
    } else if m.contains("plus") {
        (1242, 2208, 3.0)
    } else if m.contains("se")
        || m.contains("iphone 8")
        || m.contains("iphone 7")
        || m.contains("iphone 6")
    {
        (750, 1334, 2.0)
    } else if m.contains("ipad") {
        (1668, 2388, 2.0)
    } else {
        return None;
    };
    Some(spec)
}

/// Reads width/height directly from a PNG IHDR header without decoding pixel data.
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

/// Infers the UIKit scale factor (@2x vs @3x) from measured pixel dimensions and model hints.
pub fn infer_scale(width: u32, height: u32, model: &str) -> f64 {
    if let Some((mw, mh, scale)) = model_display_spec(model) {
        let long = width.max(height);
        let model_long = mw.max(mh);
        if long.abs_diff(model_long) <= 24 {
            return scale;
        }
    }
    let long = width.max(height);
    let short = width.min(height);
    let aspect = long as f64 / short.max(1) as f64;
    if model.to_ascii_lowercase().contains("ipad")
        || (width >= 2048 && height >= 2048)
        || aspect < 1.6
    {
        2.0
    } else if long >= 2200 && short >= 1080 {
        3.0
    } else {
        2.0
    }
}

/// Discovers physical iPhones (devicectl -> cfgutil -> idevice_id) and booted iOS simulators (simctl).
pub async fn discover_all_devices() -> Vec<IosDevice> {
    let mut devices = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(Ok(out)) = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::process::Command::new("xcrun")
            .args(["simctl", "list", "devices", "booted", "-j"])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    {
        if out.status.success() {
            for dev in parse_simctl_booted_json(&String::from_utf8_lossy(&out.stdout)) {
                if seen.insert(dev.udid.clone()) {
                    devices.push(dev);
                }
            }
        }
    }

    for dev in discover_physical_devices().await {
        if seen.insert(dev.udid.clone()) {
            devices.push(dev);
        }
    }

    for dev in &mut devices {
        if dev.is_simulator {
            if let Ok(png) = simulator_screenshot_bytes(&dev.udid).await {
                if let Some((w, h)) = png_dimensions(&png) {
                    let landscape = w > h;
                    let (pw, ph) = if landscape { (h, w) } else { (w, h) };
                    dev.width = pw;
                    dev.height = ph;
                    dev.scale = infer_scale(pw, ph, &format!("{} {}", dev.name, dev.model));
                }
            }
        }
    }
    devices
}

pub async fn discover_physical_devices() -> Vec<IosDevice> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    {
        let tmp =
            std::env::temp_dir().join(format!("skyiphone-devicectl-{}.json", uuid::Uuid::new_v4()));
        if let Ok(Ok(res)) = tokio::time::timeout(
            Duration::from_secs(8),
            tokio::process::Command::new("xcrun")
                .args([
                    "devicectl",
                    "list",
                    "devices",
                    "--json-output",
                    &tmp.to_string_lossy(),
                ])
                .stdin(Stdio::null())
                .output(),
        )
        .await
        {
            if res.status.success() {
                if let Ok(text) = tokio::fs::read_to_string(&tmp).await {
                    for dev in parse_devicectl_json(&text) {
                        if seen.insert(dev.udid.clone()) {
                            out.push(dev);
                        }
                    }
                }
            }
        }
        let _ = tokio::fs::remove_file(&tmp).await;
    }

    if let Ok(Ok(res)) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("cfgutil")
            .args(["--format", "JSON", "list"])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    {
        if res.status.success() {
            for dev in super::parse_cfgutil_json(&String::from_utf8_lossy(&res.stdout)) {
                if seen.insert(dev.udid.clone()) {
                    out.push(dev);
                }
            }
        }
    }

    if let Ok(Ok(res)) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("idevice_id")
            .arg("-l")
            .stdin(Stdio::null())
            .output(),
    )
    .await
    {
        if res.status.success() {
            for udid in super::parse_idevice_id_output(&String::from_utf8_lossy(&res.stdout)) {
                if seen.insert(udid.clone()) {
                    let (w, h, scale) = model_display_spec(&udid).unwrap_or((1179, 2556, 3.0));
                    out.push(IosDevice {
                        udid,
                        name: "iPhone".to_owned(),
                        model: "iPhone".to_owned(),
                        ios_version: "unknown".to_owned(),
                        connection: "USB".to_owned(),
                        is_simulator: false,
                        width: w,
                        height: h,
                        scale,
                        pairing_state: None,
                    });
                }
            }
        }
    }
    out
}

/// Captures a PNG screenshot directly from a booted iOS simulator via `simctl io screenshot`.
pub async fn simulator_screenshot_bytes(udid: &str) -> anyhow::Result<Vec<u8>> {
    let tmp = std::env::temp_dir().join(format!("skyiphone-sim-{}.png", uuid::Uuid::new_v4()));
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("xcrun")
            .args(["simctl", "io", udid, "screenshot", &tmp.to_string_lossy()])
            .stdin(Stdio::null())
            .output(),
    )
    .await;
    let out = res??;
    if !out.status.success() {
        let _ = tokio::fs::remove_file(&tmp).await;
        anyhow::bail!(
            "simctl screenshot failed for {udid}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let bytes = tokio::fs::read(&tmp).await?;
    let _ = tokio::fs::remove_file(&tmp).await;
    if png_dimensions(&bytes).is_none() {
        anyhow::bail!("simctl returned invalid PNG for {udid}");
    }
    Ok(bytes)
}

/// Launches an app on a booted simulator via `xcrun simctl launch`.
pub async fn simulator_launch_app(udid: &str, bundle_id: &str) -> anyhow::Result<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new("xcrun")
            .args(["simctl", "launch", udid, bundle_id])
            .stdin(Stdio::null())
            .output(),
    )
    .await??;
    if !out.status.success() {
        anyhow::bail!(
            "simctl launch {bundle_id} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(format!(
        "Launched {bundle_id} on iOS simulator {udid}: {}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

pub fn default_wda_url() -> String {
    std::env::var("SKYIPHONE_WDA_URL").unwrap_or_else(|_| "http://127.0.0.1:8100".to_owned())
}

pub fn default_wda_mjpeg_url(wda_url: &str) -> String {
    if let Ok(custom) = std::env::var("SKYIPHONE_WDA_MJPEG_URL") {
        if !custom.trim().is_empty() {
            return custom;
        }
    }
    if let Ok(mut url) = reqwest::Url::parse(wda_url) {
        let port = url.port_or_known_default().unwrap_or(8100);
        if url.set_port(Some(port.saturating_add(1000))).is_ok() {
            return url.to_string();
        }
    }
    "http://127.0.0.1:9100".to_owned()
}

pub fn is_xcrun_available() -> bool {
    Path::new("/usr/bin/xcrun").exists()
}

#[cfg(test)]
mod tests {
    use super::super::geometry::IosScreenGeometry;
    use super::*;

    #[test]
    fn parses_booted_simulators_and_skips_shutdown() {
        let sample = r#"{
          "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-27-2": [
              {"udid":"40A8085B-C7DB-4E17-BB82-85A3F1B214E9","name":"iPhone 17","deviceTypeIdentifier":"com.apple.CoreSimulator.SimDeviceType.iPhone-17","state":"Booted","isAvailable":true},
              {"udid":"DEADBEEF","name":"iPad","state":"Shutdown","isAvailable":true}
            ]
          }
        }"#;
        let list = parse_simctl_booted_json(sample);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].udid, "40A8085B-C7DB-4E17-BB82-85A3F1B214E9");
        assert_eq!(list[0].ios_version, "27.2");
        assert!(list[0].is_simulator);
        assert_eq!(
            (list[0].width, list[0].height, list[0].scale),
            (1206, 2622, 3.0)
        );
        assert_eq!(
            IosScreenGeometry::portrait(list[0].width, list[0].height, list[0].scale)
                .oriented_points(),
            (402.0, 874.0)
        );
    }

    #[test]
    fn parses_physical_devicectl_and_excludes_simulators() {
        let sample = r#"{
          "result": {
            "devices": [
              {
                "identifier": "SIM-1",
                "visibilityClass": "simulators",
                "properties": {"hardware": {"udid": "SIM-1", "fidelity": "simulated", "productFamily": "iPhone"}}
              },
              {
                "identifier": "00008110-001122334455",
                "properties": {
                  "hardware": {"udid": "00008110-001122334455", "fidelity": "physical", "marketingName": "iPhone 15 Pro", "productType": "iPhone16,1", "osPlatform": "iOS", "productFamily": "iPhone"},
                  "software": {"osVersionNumber": {"stringValue": "17.4"}},
                  "state": {"name": "Work iPhone"},
                  "connection": {"transportType": "USB", "pairingState": "paired"}
                }
              }
            ]
          }
        }"#;
        let list = parse_devicectl_json(sample);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].udid, "00008110-001122334455");
        assert_eq!(list[0].ios_version, "17.4");
        assert!(!list[0].is_simulator);
        assert_eq!(list[0].pairing_state.as_deref(), Some("paired"));
        assert_eq!(
            (list[0].width, list[0].height, list[0].scale),
            (1179, 2556, 3.0)
        );
    }

    #[test]
    fn model_specs_and_scale_inference() {
        assert_eq!(
            model_display_spec("iPhone SE (3rd generation)"),
            Some((750, 1334, 2.0))
        );
        assert_eq!(
            model_display_spec("iPhone 17 Pro Max"),
            Some((1320, 2868, 3.0))
        );
        assert_eq!(infer_scale(1206, 2622, "iPhone 17"), 3.0);
        assert_eq!(infer_scale(750, 1334, "iPhone SE"), 2.0);
        assert_eq!(infer_scale(2048, 2732, "iPad"), 2.0);
    }
}
