use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::adb::Adb;
use crate::geometry::GeometrySnapshot;

const DUMP_PATH: &str = "/data/local/tmp/skyiphone-uiautomator.xml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiElement {
    pub text: String,
    pub content_desc: String,
    pub resource_id: String,
    pub class: String,
    pub clickable: bool,
    pub enabled: bool,
    /// Physical screen bounds `[left, top, right, bottom]`.
    pub bounds: [i32; 4],
}

impl UiElement {
    pub fn label(&self) -> &str {
        if !self.text.is_empty() {
            &self.text
        } else if !self.content_desc.is_empty() {
            &self.content_desc
        } else {
            &self.resource_id
        }
    }

    pub fn center_physical(&self) -> (i32, i32) {
        (
            (self.bounds[0] + self.bounds[2]) / 2,
            (self.bounds[1] + self.bounds[3]) / 2,
        )
    }

    /// Maps physical bounds center into model wire coordinates given the physical display size.
    pub fn center_wire(
        &self,
        physical_w: u32,
        physical_h: u32,
        snap: &GeometrySnapshot,
    ) -> (u32, u32) {
        let (cx, cy) = self.center_physical();
        let mx = cx as f64 * snap.wire_w as f64 / physical_w.max(1) as f64;
        let my = cy as f64 * snap.wire_h as f64 / physical_h.max(1) as f64;
        snap.map_point(mx, my)
    }
}

pub fn parse_bounds(raw: &str) -> Option<[i32; 4]> {
    // Format: "[left,top][right,bottom]"
    let (a, b) = raw.split_once("][")?;
    let a = a.strip_prefix('[')?;
    let b = b.strip_suffix(']')?;
    let (l, t) = a.split_once(',')?;
    let (r, bot) = b.split_once(',')?;
    let bounds = [
        l.trim().parse().ok()?,
        t.trim().parse().ok()?,
        r.trim().parse().ok()?,
        bot.trim().parse().ok()?,
    ];
    if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
        return None;
    }
    Some(bounds)
}

/// Parses `uiautomator dump` XML, keeping visible elements with non-empty on-screen bounds.
pub fn parse_uiautomator_xml(xml: &str, screen_w: i32, screen_h: i32) -> Result<Vec<UiElement>> {
    let doc = roxmltree::Document::parse(xml).context("invalid UIAutomator XML")?;
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("node")) {
        if node
            .ancestors()
            .any(|a| a.attribute("visible-to-user") == Some("false"))
        {
            continue;
        }
        let Some(bounds) = node.attribute("bounds").and_then(parse_bounds) else {
            continue;
        };
        if bounds[2] <= 0 || bounds[3] <= 0 {
            continue;
        }
        if screen_w > 0 && bounds[0] >= screen_w {
            continue;
        }
        if screen_h > 0 && bounds[1] >= screen_h {
            continue;
        }
        let text = node.attribute("text").unwrap_or("").trim().to_owned();
        let content_desc = node
            .attribute("content-desc")
            .unwrap_or("")
            .trim()
            .to_owned();
        let resource_id = node
            .attribute("resource-id")
            .unwrap_or("")
            .trim()
            .to_owned();
        let class = node
            .attribute("class")
            .unwrap_or("")
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_owned();
        let clickable = node.attribute("clickable") == Some("true");
        let enabled = node.attribute("enabled") != Some("false");
        // Keep actionable nodes and labelled leaf nodes; skip empty layout containers.
        if !clickable && text.is_empty() && content_desc.is_empty() {
            continue;
        }
        out.push(UiElement {
            text,
            content_desc,
            resource_id,
            class,
            clickable,
            enabled,
            bounds,
        });
    }
    Ok(out)
}

/// Ranks visible enabled elements by match quality (exact > prefix > substring) and clickability.
/// Prefix matching handles OEM launcher badges such as `"设置"有 1 条通知` on ColorOS.
pub fn find_element<'a>(elements: &'a [UiElement], query: &str) -> Option<&'a UiElement> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let ql = q.to_lowercase();
    let score = |e: &UiElement| -> Option<u32> {
        if !e.enabled {
            return None;
        }
        let t = e.text.trim().to_lowercase();
        let d = e.content_desc.trim().to_lowercase();
        let clickable_bonus = if e.clickable { 0 } else { 100 };
        let rank = if (!t.is_empty() && t == ql) || (!d.is_empty() && d == ql) {
            0
        } else if (!d.is_empty()
            && d.trim_matches(|c| c == '"' || c == '“' || c == '”')
                .starts_with(&ql))
            || (!t.is_empty() && t.starts_with(&ql))
        {
            1
        } else if (!t.is_empty() && t.contains(&ql)) || (!d.is_empty() && d.contains(&ql)) {
            2
        } else if !e.resource_id.is_empty() && e.resource_id.to_lowercase().contains(&ql) {
            3
        } else {
            return None;
        };
        Some(rank + clickable_bonus)
    };
    elements
        .iter()
        .filter_map(|e| score(e).map(|s| (s, e)))
        .min_by_key(|(s, _)| *s)
        .map(|(_, e)| e)
}

/// Builds a compact clickable-element context block for the model's text instruction.
pub fn format_clickable_context(
    elements: &[UiElement],
    physical_w: u32,
    physical_h: u32,
    snap: &GeometrySnapshot,
    max_items: usize,
) -> String {
    let mut lines = Vec::new();
    for el in elements
        .iter()
        .filter(|e| e.clickable && e.enabled)
        .take(max_items)
    {
        let (wx, wy) = el.center_wire(physical_w, physical_h, snap);
        let label =
            if !el.text.is_empty() && !el.content_desc.is_empty() && el.text != el.content_desc {
                format!("{} ({})", el.text, el.content_desc)
            } else {
                el.label().to_owned()
            };
        let short_label: String = label.chars().take(48).collect();
        if short_label.is_empty() {
            lines.push(format!("- ({wx},{wy}) {}", el.class));
        } else {
            lines.push(format!("- \"{short_label}\" at ({wx},{wy})"));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\n[UIAutomator clickable elements in {}x{} screen coordinates]:\n{}",
        snap.wire_w,
        snap.wire_h,
        lines.join("\n")
    )
}

/// Runs `uiautomator dump` to a private temp path on-device, reads XML, and removes the temp file.
pub async fn dump_elements(
    adb: &Adb,
    serial: &str,
    physical_w: u32,
    physical_h: u32,
) -> Result<Vec<UiElement>> {
    let cmd = format!(
        "uiautomator dump {DUMP_PATH} >/dev/null 2>&1 && cat {DUMP_PATH}; rm -f {DUMP_PATH}"
    );
    let xml = adb
        .shell(serial, &cmd)
        .await
        .context("uiautomator dump failed")?;
    parse_uiautomator_xml(&xml, physical_w as i32, physical_h as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_XML: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="" resource-id="" class="android.widget.FrameLayout" package="com.android.launcher" content-desc="" clickable="false" bounds="[0,0][1440,3168]">
    <node index="0" text="" resource-id="com.android.launcher:id/dock" class="android.widget.FrameLayout" clickable="false" visible-to-user="false" bounds="[0,2800][1440,3168]">
      <node text="HiddenApp" content-desc="" resource-id="id/hidden" class="android.widget.TextView" clickable="true" bounds="[0,2800][200,3000]" />
    </node>
    <node index="1" text="Settings" resource-id="com.android.launcher:id/icon" class="android.widget.TextView" content-desc="Settings &amp; Preferences" clickable="true" enabled="true" visible-to-user="true" bounds="[100,2000][380,2280]" />
    <node index="2" text="" resource-id="com.android.launcher:id/camera" class="android.widget.ImageView" content-desc="相机 &quot;拍照&quot; &lt;快捷&gt;" clickable="true" visible-to-user="true" bounds="[1060,2000][1340,2280]" />
    <node index="3" text="" resource-id="" class="android.view.View" clickable="true" visible-to-user="true" bounds="[-50,1500][100,1700]" />
    <node index="4" text="Offscreen" resource-id="" class="android.widget.TextView" clickable="true" visible-to-user="true" bounds="[0,3200][200,3400]" />
  </node>
</hierarchy>"#;

    #[test]
    fn parses_xml_entities_nested_and_invisible_filtering() {
        let els = parse_uiautomator_xml(SAMPLE_XML, 1440, 3168).unwrap();
        assert_eq!(
            els.len(),
            3,
            "hidden and offscreen nodes must be filtered: {els:?}"
        );
        assert_eq!(els[0].text, "Settings");
        assert_eq!(els[0].content_desc, "Settings & Preferences");
        assert_eq!(els[1].content_desc, "相机 \"拍照\" <快捷>");
        assert_eq!(els[2].bounds, [-50, 1500, 100, 1700]);
    }

    #[test]
    fn maps_physical_bounds_to_wire_and_finds_elements() {
        let els = parse_uiautomator_xml(SAMPLE_XML, 1440, 3168).unwrap();
        let snap = GeometrySnapshot::passthrough(480, 1056);
        let cam = find_element(&els, "相机").unwrap();
        let (wx, wy) = cam.center_wire(1440, 3168, &snap);
        // Center physical (1200, 2140) -> wire (400, 713)
        assert_eq!((wx, wy), (400, 713));
        assert_eq!(find_element(&els, "preferences").unwrap().text, "Settings");

        let ctx = format_clickable_context(&els, 1440, 3168, &snap, 20);
        assert!(ctx.contains("Settings & Preferences"));
        assert!(ctx.contains("480x1056"));
        assert!(!ctx.contains("HiddenApp"));
    }
}
