//! `pretend-devices` builds only: devices that don't exist, to try sending to several of them on
//! a PC that has no others. Nothing leaves the PC; a send just takes a few seconds.

use std::time::{SystemTime, UNIX_EPOCH};

use cloudwind_shelf_core::{
    Device, DeviceId, DeviceType, Result, SendHandle, SendProgress, SendState, ShelfError,
};

const PREFIX: &str = "pretend:";

const DEVICES: [(&str, DeviceType, bool); 11] = [
    ("MacBook", DeviceType::Desktop, true),
    ("iPad", DeviceType::Mobile, true),
    ("Work Laptop", DeviceType::Desktop, false),
    ("Studio PC", DeviceType::Desktop, true),
    ("Galaxy Tab", DeviceType::Mobile, true),
    ("Mac mini", DeviceType::Desktop, true),
    ("Living Room", DeviceType::Desktop, true),
    ("Old Phone", DeviceType::Mobile, true),
    ("ThinkPad", DeviceType::Desktop, true),
    ("Media PC", DeviceType::Desktop, true),
    ("Spare Tablet", DeviceType::Mobile, true),
];

/// Three of them, or as many as `%TEMP%\perch-pretend-devices.txt` says.
pub(crate) fn devices() -> Vec<Device> {
    let count = std::fs::read_to_string(std::env::temp_dir().join("perch-pretend-devices.txt"))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(3);
    DEVICES
        .into_iter()
        .take(count)
        .map(|(alias, device_type, online)| Device {
            id: DeviceId(format!("{PREFIX}{alias}")),
            alias: alias.into(),
            device_type,
            online,
            queues_offline: true,
        })
        .collect()
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis())
}

/// `None` for a device that is real.
pub(crate) fn send(device: &DeviceId, items: usize) -> Option<Result<SendHandle>> {
    let name = device.0.strip_prefix(PREFIX)?;
    Some(if items == 0 {
        Err(ShelfError::InvalidInput("Nothing to send".into()))
    } else {
        Ok(SendHandle(format!("{PREFIX}{name}:{items}:{}", now_ms())))
    })
}

pub(crate) fn progress(handle: &SendHandle) -> Option<SendProgress> {
    let mut parts = handle.0.strip_prefix(PREFIX)?.split(':');
    let (name, items, start) = (parts.next()?, parts.next()?, parts.next()?);
    let items: u32 = items.parse().ok()?;
    let elapsed = now_ms().saturating_sub(start.parse().ok()?) as u64;
    let (wait, takes) = match name {
        "Work Laptop" => (8000, 1000),
        "iPad" => (300, 2400),
        _ => (200, 1300),
    };
    let sent = elapsed.saturating_sub(wait).min(takes);
    Some(SendProgress {
        state: if elapsed < wait {
            SendState::Queued
        } else if sent < takes {
            SendState::Sending
        } else {
            SendState::Done
        },
        bytes_sent: sent,
        bytes_total: takes,
        items_done: (u64::from(items) * sent / takes) as u32,
        items_total: items,
    })
}
