use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::adb::Adb;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppTarget {
    Package(String),
    Camera { package: String },
}

/// Resolves common Chinese/English app aliases or raw package names into launch targets.
pub fn resolve_app(query: &str, brand: &str) -> AppTarget {
    let q = query.trim();
    let lower = q.to_ascii_lowercase();
    let pkg = match lower.as_str() {
        "微信" | "wechat" | "weixin" => "com.tencent.mm".to_owned(),
        "支付宝" | "alipay" => "com.eg.android.AlipayGphone".to_owned(),
        "qq" => "com.tencent.mobileqq".to_owned(),
        "抖音" | "douyin" | "tiktok" => "com.ss.android.ugc.aweme".to_owned(),
        "淘宝" | "taobao" => "com.taobao.taobao".to_owned(),
        "京东" | "jd" => "com.jingdong.app.mall".to_owned(),
        "拼多多" | "pinduoduo" => "com.xunmeng.pinduoduo".to_owned(),
        "美团" | "meituan" => "com.sankuai.meituan".to_owned(),
        "高德地图" | "高德" | "amap" => "com.autonavi.minimap".to_owned(),
        "百度地图" | "baidumap" => "com.baidu.BaiduMap".to_owned(),
        "b站" | "哔哩哔哩" | "bilibili" => "tv.danmaku.bili".to_owned(),
        "小红书" | "xiaohongshu" | "rednote" => "com.xingin.xhs".to_owned(),
        "微博" | "weibo" => "com.sina.weibo".to_owned(),
        "网易云音乐" | "netease" => "com.netease.cloudmusic".to_owned(),
        "qq音乐" => "com.tencent.qqmusic".to_owned(),
        "设置" | "settings" | "setting" => "com.android.settings".to_owned(),
        "浏览器" | "chrome" => "com.android.chrome".to_owned(),
        "文件" | "文件管理" | "files" => "com.android.fileexplorer".to_owned(),
        "电话" | "拨号" | "phone" | "dialer" => "com.android.dialer".to_owned(),
        "短信" | "信息" | "messages" => "com.google.android.apps.messaging".to_owned(),
        "日历" | "calendar" => "com.google.android.calendar".to_owned(),
        "时钟" | "闹钟" | "clock" => "com.google.android.deskclock".to_owned(),
        "计算器" | "calculator" => "com.android.calculator2".to_owned(),
        "相机" | "拍照" | "camera" => {
            return AppTarget::Camera {
                package: camera_package_for_brand(brand).to_owned(),
            }
        }
        _ => {
            if q.contains('.')
                && q.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
            {
                return AppTarget::Package(q.to_owned());
            }
            return AppTarget::Package(q.to_owned());
        }
    };
    AppTarget::Package(pkg)
}

pub fn camera_package_for_brand(brand: &str) -> &'static str {
    match brand.trim().to_ascii_lowercase().as_str() {
        "oppo" | "oneplus" | "realme" => "com.oplus.camera",
        "xiaomi" | "redmi" | "poco" => "com.android.camera",
        "vivo" | "iqoo" => "com.android.camera",
        "huawei" | "honor" => "com.huawei.camera",
        "samsung" => "com.sec.android.app.camera",
        _ => "com.google.android.GoogleCamera",
    }
}

pub fn build_launch_command(target: &AppTarget) -> String {
    match target {
        AppTarget::Package(pkg) => {
            format!("monkey -p {pkg} -c android.intent.category.LAUNCHER 1 2>&1")
        }
        AppTarget::Camera { package } => format!(
            "am start -a android.media.action.STILL_IMAGE_CAMERA >/dev/null 2>&1 || \
             monkey -p {package} -c android.intent.category.LAUNCHER 1 2>&1"
        ),
    }
}

pub async fn launch_app(adb: &Adb, serial: &str, query: &str) -> Result<String> {
    if query.trim().is_empty() {
        bail!("app name or package must not be empty");
    }
    let brand = adb
        .shell(serial, "getprop ro.product.brand")
        .await
        .unwrap_or_default();
    let target = resolve_app(query, brand.trim());
    let cmd = build_launch_command(&target);
    let out = adb.shell(serial, &cmd).await?;
    if out.contains("No activities found") || out.contains("monkey aborted") {
        bail!("could not launch '{query}': {}", out.trim());
    }
    let label = match &target {
        AppTarget::Package(p) => p.clone(),
        AppTarget::Camera { package } => format!("camera ({package})"),
    };
    Ok(format!("Launched {label} on {serial}"))
}

pub fn alias_summary() -> String {
    [
        ("微信/wechat", "com.tencent.mm"),
        ("支付宝/alipay", "com.eg.android.AlipayGphone"),
        ("相机/camera", "brand camera"),
        ("设置/settings", "com.android.settings"),
        ("抖音/douyin", "com.ss.android.ugc.aweme"),
        ("淘宝/taobao", "com.taobao.taobao"),
        ("高德地图/amap", "com.autonavi.minimap"),
        ("bilibili", "tv.danmaku.bili"),
        ("小红书/rednote", "com.xingin.xhs"),
    ]
    .iter()
    .map(|(a, p)| format!("{a} -> {p}"))
    .collect::<Vec<_>>()
    .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_aliases_and_brand_cameras() {
        assert_eq!(
            resolve_app("微信", "OPPO"),
            AppTarget::Package("com.tencent.mm".to_owned())
        );
        assert_eq!(
            resolve_app("alipay", "Xiaomi"),
            AppTarget::Package("com.eg.android.AlipayGphone".to_owned())
        );
        assert_eq!(
            resolve_app("com.example.app", "Google"),
            AppTarget::Package("com.example.app".to_owned())
        );
        assert_eq!(
            resolve_app("相机", "OPPO"),
            AppTarget::Camera {
                package: "com.oplus.camera".to_owned()
            }
        );
        assert_eq!(
            resolve_app("camera", "samsung"),
            AppTarget::Camera {
                package: "com.sec.android.app.camera".to_owned()
            }
        );
        assert!(
            build_launch_command(&resolve_app("微信", "OPPO")).contains("monkey -p com.tencent.mm")
        );
    }
}
