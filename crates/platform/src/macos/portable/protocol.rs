// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Identify USB MTP/PTP functions without claiming an interface or starting a photo session.

use std::collections::HashMap;
use std::time::Duration;

use arke_core::remote::Scheme;
use nusb::MaybeFuture as _;
use nusb::descriptors::TransferType;
use nusb::transfer::{ControlIn, ControlType, Direction, Recipient};
use parking_lot::Mutex;

use super::{Fingerprint, MtpDeviceInfo};

const DESCRIPTOR_TIMEOUT: Duration = Duration::from_millis(300);
// device_key collapses separators, so its ordinary model-name slugs cannot contain this marker.
const PTP_KEY_PREFIX: &str = "ptp--";

pub(super) fn device_key(base: &str, scheme: Scheme) -> String {
    if scheme == Scheme::Ptp {
        format!("{PTP_KEY_PREFIX}{base}")
    } else {
        debug_assert_eq!(scheme, Scheme::Mtp);
        base.to_owned()
    }
}

pub(super) fn key_scheme(key: &str) -> Scheme {
    if key.starts_with(PTP_KEY_PREFIX) {
        Scheme::Ptp
    } else {
        Scheme::Mtp
    }
}

#[derive(Default)]
pub(super) struct Protocols(Mutex<HashMap<nusb::DeviceId, (Fingerprint, Scheme)>>);

impl Protocols {
    pub(super) fn retain(&self, devices: &[mtp_rs::transport::UsbDeviceInfo]) {
        self.0
            .lock()
            .retain(|id, _| devices.iter().any(|d| d.native_info().id() == *id));
    }

    pub(super) fn detect(&self, info: &MtpDeviceInfo, native: &nusb::DeviceInfo) -> Scheme {
        let fingerprint = Fingerprint::from(info);
        let mut known = self.0.lock();
        if let Some((previous, scheme)) = known.get(&native.id())
            && *previous == fingerprint
        {
            return *scheme;
        }
        let scheme = probe(native);
        if let Some(scheme) = scheme {
            known.insert(native.id(), (fingerprint, scheme));
        }
        drop(known);
        // Keep legacy responders working when optional descriptors are absent. Never infer PTP
        // from a missing MTP string: both protocols share USB class 06/01/01. Retry unconfirmed
        // metadata next time, rather than caching a transient control-transfer failure as MTP.
        scheme.unwrap_or(Scheme::Mtp)
    }
}

fn probe(info: &nusb::DeviceInfo) -> Option<Scheme> {
    let compatible = info.open().wait().ok().and_then(|device| {
        let config = device.active_configuration().ok()?;
        let interfaces: Vec<_> = config
            .interfaces()
            .flat_map(|interface| {
                interface
                    .alt_settings()
                    .filter(|i| {
                        if matches!(i.class(), 6 | 0xff) && i.subclass() == 1 && i.protocol() == 1 {
                            return true;
                        }
                        let endpoints: Vec<_> = i
                            .endpoints()
                            .map(|e| (e.direction(), e.transfer_type()))
                            .collect();
                        i.class() == 0xff
                            && [
                                (Direction::In, TransferType::Bulk),
                                (Direction::Out, TransferType::Bulk),
                                (Direction::In, TransferType::Interrupt),
                            ]
                            .iter()
                            .all(|e| endpoints.contains(e))
                    })
                    .map(|i| i.interface_number())
                    .collect::<Vec<_>>()
            })
            .collect();
        if interfaces.is_empty() {
            return None;
        }
        read_compatible(&interfaces, |request| {
            device.control_in(request, DESCRIPTOR_TIMEOUT).wait().ok()
        })
    });
    compatible.or_else(|| {
        info.interfaces()
            .find_map(|i| match i.interface_string().map(str::trim) {
                Some(s) if s.eq_ignore_ascii_case("MTP") => Some(Scheme::Mtp),
                Some(s) if s.eq_ignore_ascii_case("PTP") => Some(Scheme::Ptp),
                _ => None,
            })
    })
}

// Microsoft OS 1.0 compatible IDs explicitly distinguish Android's MTP and PTP functions.
// Only device control-IN requests are issued: no interface claim, configuration or PTP command.
fn read_compatible(
    interfaces: &[u8],
    mut read: impl FnMut(ControlIn) -> Option<Vec<u8>>,
) -> Option<Scheme> {
    let signature = read(ControlIn {
        control_type: ControlType::Standard,
        recipient: Recipient::Device,
        request: 6,
        value: 0x03ee,
        index: 0,
        length: 18,
    })?;
    if signature.len() != 18
        || signature[..2] != [18, 3]
        || signature[2..16] != *b"M\0S\0F\0T\0\x31\0\x30\0\x30\0"
        || signature[16] == 0
    {
        return None;
    }
    let request = ControlIn {
        control_type: ControlType::Vendor,
        recipient: Recipient::Device,
        request: signature[16],
        value: 0,
        index: 4,
        length: 16,
    };
    let header = read(request)?;
    let length = compatible_length(&header)?;
    let bytes = read(ControlIn { length, ..request })?;
    if bytes.len() != usize::from(length) || compatible_length(&bytes[..16])? != length {
        return None;
    }
    let mut found = None;
    for function in bytes[16..].as_chunks::<24>().0 {
        if !interfaces.contains(&function[0]) {
            continue;
        }
        let scheme = match &function[2..10] {
            b"MTP\0\0\0\0\0" => Scheme::Mtp,
            b"PTP\0\0\0\0\0" => Scheme::Ptp,
            _ => continue,
        };
        if found.is_some_and(|previous| previous != scheme) {
            return None;
        }
        found = Some(scheme);
    }
    found
}

fn compatible_length(header: &[u8]) -> Option<u16> {
    if header.len() != 16 || header[4..8] != [0, 1, 4, 0] {
        return None;
    }
    let length = u32::from_le_bytes(header[..4].try_into().ok()?);
    (length == 16 + 24 * u32::from(header[8]))
        .then(|| u16::try_from(length).ok())
        .flatten()
}

#[cfg(test)]
mod tests;
