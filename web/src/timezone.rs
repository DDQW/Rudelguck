use js_sys::{Array, Intl::DateTimeFormat, Object, Reflect};
use wasm_bindgen::JsValue;

pub(crate) fn browser_zone() -> String {
    let options = DateTimeFormat::new(&Array::new(), &Object::new()).resolved_options();
    Reflect::get(&options, &"timeZone".into())
        .ok()
        .and_then(|value| value.as_string())
        .unwrap_or_else(|| "UTC".into())
}

fn local_formatter(fields: &[(&str, &str)]) -> DateTimeFormat {
    let options = Object::new();
    for &(key, value) in fields {
        let _ = Reflect::set(&options, &key.into(), &value.into());
    }
    DateTimeFormat::new(&Array::of1(&"en-GB".into()), &options)
}

pub(crate) fn schedule_date_formatter() -> DateTimeFormat {
    local_formatter(&[("weekday", "short"), ("day", "numeric"), ("month", "short")])
}

pub(crate) fn schedule_formatter() -> DateTimeFormat {
    local_formatter(&[
        ("day", "numeric"),
        ("month", "short"),
        ("hour", "2-digit"),
        ("minute", "2-digit"),
        ("hourCycle", "h23"),
        ("timeZoneName", "shortOffset"),
    ])
}

pub(crate) fn invite_formatter() -> DateTimeFormat {
    local_formatter(&[
        ("weekday", "short"),
        ("year", "numeric"),
        ("month", "long"),
        ("day", "numeric"),
        ("hour", "2-digit"),
        ("minute", "2-digit"),
        ("timeZoneName", "short"),
    ])
}

pub(crate) fn start_time(formatter: &DateTimeFormat, entry: &serde_json::Value) -> Option<String> {
    format_timestamp(formatter, entry["start_ms"].as_i64()?)
}

pub(crate) fn format_timestamp(formatter: &DateTimeFormat, timestamp: i64) -> Option<String> {
    formatter
        .format()
        .call1(&JsValue::UNDEFINED, &JsValue::from_f64(timestamp as f64))
        .ok()?
        .as_string()
}
