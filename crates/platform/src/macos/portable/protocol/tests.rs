// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::collections::VecDeque;

use super::*;

fn signature() -> Vec<u8> {
    let mut bytes = vec![18, 3];
    bytes.extend("MSFT100".encode_utf16().flat_map(u16::to_le_bytes));
    bytes.extend([42, 0]);
    bytes
}

fn compatible(functions: &[(u8, &[u8])]) -> Vec<u8> {
    let mut bytes = vec![0; 16 + 24 * functions.len()];
    let length = bytes.len() as u32;
    bytes[..4].copy_from_slice(&length.to_le_bytes());
    bytes[4..8].copy_from_slice(&[0, 1, 4, 0]);
    bytes[8] = functions.len() as u8;
    for (function, (interface, id)) in bytes[16..]
        .as_chunks_mut::<24>()
        .0
        .iter_mut()
        .zip(functions)
    {
        function[0] = *interface;
        function[1] = 1;
        function[2..2 + id.len()].copy_from_slice(id);
    }
    bytes
}

fn detect(bytes: Vec<u8>, interfaces: &[u8]) -> Option<Scheme> {
    let mut replies = VecDeque::from([signature(), bytes[..16].to_vec(), bytes]);
    let mut requests = Vec::new();
    let result = read_compatible(interfaces, |request| {
        requests.push(request);
        replies.pop_front()
    });
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].control_type, ControlType::Standard);
    assert_eq!(requests[0].value, 0x03ee);
    assert_eq!(requests[0].length, 18);
    for request in &requests[1..] {
        assert_eq!(request.control_type, ControlType::Vendor);
        assert_eq!(request.recipient, Recipient::Device);
        assert_eq!(request.request, 42);
        assert_eq!(request.index, 4);
        assert_eq!(request.value, 0);
    }
    assert_eq!(requests[1].length, 16);
    assert!(requests[2].length <= 16 + 24 * 255);
    result
}

#[test]
fn explicit_ids_distinguish_ptp_from_mtp_on_the_same_usb_class() {
    assert_eq!(detect(compatible(&[(0, b"PTP")]), &[0]), Some(Scheme::Ptp));
    assert_eq!(detect(compatible(&[(0, b"MTP")]), &[0]), Some(Scheme::Mtp));
    assert_eq!(
        detect(compatible(&[(0, b"WINUSB"), (1, b"PTP")]), &[1]),
        Some(Scheme::Ptp)
    );
    assert_eq!(
        detect(compatible(&[(0, b"PTP"), (1, b"MTP")]), &[1]),
        Some(Scheme::Mtp)
    );
    assert_eq!(
        detect(compatible(&[(0, b"PTP"), (1, b"MTP")]), &[0, 1]),
        None
    );
    assert_eq!(detect(compatible(&[(0, b"PTP")]), &[1]), None);
    assert_eq!(detect(compatible(&[(0, b"WINUSB")]), &[0]), None);
}

#[test]
fn missing_or_malformed_metadata_never_means_ptp() {
    assert_eq!(read_compatible(&[0], |_| None), None);
    for signature in [vec![], vec![0; 18], vec![18, 3]] {
        let mut calls = 0;
        assert_eq!(
            read_compatible(&[0], |_| {
                calls += 1;
                Some(signature.clone())
            }),
            None
        );
        assert_eq!(calls, 1);
    }
    for header in [vec![], vec![0; 16], {
        let mut header = compatible(&[(0, b"PTP")])[..16].to_vec();
        header[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        header
    }] {
        let mut replies = VecDeque::from([signature(), header]);
        assert_eq!(read_compatible(&[0], |_| replies.pop_front()), None);
        assert!(replies.is_empty());
    }
    let bytes = compatible(&[(0, b"PTP")]);
    for body in [bytes[..20].to_vec(), {
        let mut body = bytes.clone();
        body[8] = 2;
        body
    }] {
        let mut replies = VecDeque::from([signature(), bytes[..16].to_vec(), body]);
        assert_eq!(read_compatible(&[0], |_| replies.pop_front()), None);
    }
}

#[test]
fn ptp_keys_do_not_reuse_mtp_locations_or_collide_with_model_names() {
    let base = arke_remote::mtp::device_key("PTP camera", "owned-device");
    let mtp = device_key(&base, Scheme::Mtp);
    let ptp = device_key(&base, Scheme::Ptp);
    assert_eq!(mtp, base);
    assert_ne!(mtp, ptp);
    assert_eq!(key_scheme(&mtp), Scheme::Mtp);
    assert_eq!(key_scheme(&ptp), Scheme::Ptp);
    assert!(!base.contains("--"));
    let adapter = super::super::Mtp::new();
    assert_eq!(
        arke_remote::mtp::Portable::scheme(&adapter, &ptp),
        Scheme::Ptp
    );
}
