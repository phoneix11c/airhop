//! The kill switch, built on the Windows Filtering Platform (the engine under Windows Firewall).
//!
//! Windows' Mobile Hotspot shares the internet by itself and does not let anyone else switch that sharing
//! on and off, so Airhop controls the *forwarding* of the hotspot's traffic instead:
//!
//! * **Blocks** (kept across a crash of the service, so a crash fails closed): everything forwarded from or
//!   to a hotspot adapter is dropped.
//! * **Permits** (they live only as long as the service's session, so they vanish if it dies): hotspot
//!   traffic may be forwarded to and from the chosen source adapter, and nowhere else.
//!
//! Sharing is "on" while the permits exist and "paused" without them. Because the permit names the source
//! adapter, a hotspot client can never leave through any other adapter (no fallback).

use windows::{
    core::{GUID, PWSTR},
    Win32::{
        Foundation::HANDLE,
        NetworkManagement::WindowsFilteringPlatform::{
            FwpmEngineClose0, FwpmEngineOpen0, FwpmFilterAdd0, FwpmFilterDeleteByKey0, FwpmSubLayerAdd0, FwpmSubLayerDeleteByKey0,
            FWPM_CONDITION_DESTINATION_INTERFACE_INDEX, FWPM_CONDITION_SOURCE_INTERFACE_INDEX, FWPM_FILTER0, FWPM_FILTER_CONDITION0,
            FWPM_FILTER_FLAG_PERSISTENT, FWPM_LAYER_IPFORWARD_V4, FWPM_SESSION0, FWPM_SESSION_FLAG_DYNAMIC, FWPM_SUBLAYER0,
            FWPM_SUBLAYER_FLAG_PERSISTENT, FWP_ACTION_BLOCK, FWP_ACTION_PERMIT, FWP_ACTION_TYPE, FWP_MATCH_EQUAL, FWP_UINT32, FWP_UINT8,
        },
    },
};

const RPC_C_AUTHN_DEFAULT: u32 = 0xFFFF_FFFF;
const FWP_E_ALREADY_EXISTS: u32 = 0x8032_0009;
const FWP_E_FILTER_NOT_FOUND: u32 = 0x8032_0003;
const FWP_E_SUBLAYER_NOT_FOUND: u32 = 0x8032_0007;
const FWP_E_IN_USE: u32 = 0x8032_0005;

/// How many hotspot adapters we can handle at once (Windows has two virtual hotspot adapters).
const SLOTS: u8 = 8;

const SUBLAYER: GUID = GUID::from_u128(0xa17a_0f00_0000_4000_8000_0000_0000_a000);

#[derive(Clone, Copy)]
enum Kind {
    BlockFrom = 1,
    BlockTo = 2,
    PermitOut = 3,
    PermitIn = 4,
}

fn key(kind: Kind, slot: u8) -> GUID {
    GUID::from_u128(0xa17a_0f00_0000_4000_8000_0000_0000_0000u128 | ((kind as u128) << 8) | slot as u128)
}

fn check(code: u32, what: &str) -> Result<(), String> {
    if code == 0 {
        Ok(())
    } else if code == 5 {
        Err(format!("{what}: access denied (the service needs administrator rights)"))
    } else {
        Err(format!("{what} failed (Windows Filtering Platform error 0x{code:08x})"))
    }
}

pub struct Wfp {
    /// Blocks and the sublayer: persistent.
    persistent: HANDLE,
    /// Permits: removed by Windows when this session ends, whatever the reason.
    dynamic: HANDLE,
}

// The engine handles are plain session ids; Windows allows using them from any thread.
unsafe impl Send for Wfp {}

fn open(dynamic: bool) -> Result<HANDLE, String> {
    let mut session = FWPM_SESSION0::default();
    if dynamic {
        session.flags = FWPM_SESSION_FLAG_DYNAMIC;
    }
    let mut h = HANDLE::default();
    let rc = unsafe { FwpmEngineOpen0(windows::core::PCWSTR::null(), RPC_C_AUTHN_DEFAULT, None, Some(&session), &mut h) };
    check(rc, "opening the Windows Filtering Platform")?;
    Ok(h)
}

impl Drop for Wfp {
    fn drop(&mut self) {
        unsafe {
            FwpmEngineClose0(self.dynamic);
            FwpmEngineClose0(self.persistent);
        }
    }
}

fn name(s: &'static str) -> PWSTR {
    // static, NUL-terminated UTF-16 built once per call site is overkill here: filters are few
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    PWSTR(Box::leak(v.into_boxed_slice()).as_mut_ptr())
}

fn if_condition(field: GUID, index: u32) -> FWPM_FILTER_CONDITION0 {
    let mut c = FWPM_FILTER_CONDITION0::default();
    c.fieldKey = field;
    c.matchType = FWP_MATCH_EQUAL;
    c.conditionValue.r#type = FWP_UINT32;
    c.conditionValue.Anonymous.uint32 = index;
    c
}

impl Wfp {
    pub fn open() -> Result<Self, String> {
        let persistent = open(false)?;
        let dynamic = match open(true) {
            Ok(h) => h,
            Err(e) => {
                unsafe { FwpmEngineClose0(persistent) };
                return Err(e);
            }
        };
        let w = Wfp { persistent, dynamic };
        let mut sub = FWPM_SUBLAYER0::default();
        sub.subLayerKey = SUBLAYER;
        sub.displayData.name = name("Airhop hotspot kill switch");
        sub.flags = FWPM_SUBLAYER_FLAG_PERSISTENT;
        sub.weight = 0xF000; // evaluated before almost everything else
        let rc = unsafe { FwpmSubLayerAdd0(w.persistent, &sub, None) };
        if rc != FWP_E_ALREADY_EXISTS {
            check(rc, "creating the firewall layer")?;
        }
        Ok(w)
    }

    fn add(
        &self,
        engine: HANDLE,
        kind: Kind,
        slot: u8,
        conds: &mut [FWPM_FILTER_CONDITION0],
        action: FWP_ACTION_TYPE,
        weight: u8,
        persistent: bool,
    ) -> Result<(), String> {
        let mut f = FWPM_FILTER0::default();
        f.filterKey = key(kind, slot);
        f.displayData.name = name("Airhop hotspot filter");
        if persistent {
            f.flags = FWPM_FILTER_FLAG_PERSISTENT;
        }
        f.layerKey = FWPM_LAYER_IPFORWARD_V4;
        f.subLayerKey = SUBLAYER;
        f.weight.r#type = FWP_UINT8;
        f.weight.Anonymous.uint8 = weight;
        f.numFilterConditions = conds.len() as u32;
        f.filterCondition = conds.as_mut_ptr();
        f.action.r#type = action;
        let rc = unsafe { FwpmFilterAdd0(engine, &f, None, None) };
        if rc == FWP_E_ALREADY_EXISTS {
            return Ok(());
        }
        check(rc, "adding a firewall rule")
    }

    fn remove(&self, engine: HANDLE, kind: Kind, slot: u8) -> Result<(), String> {
        let rc = unsafe { FwpmFilterDeleteByKey0(engine, &key(kind, slot)) };
        if rc == FWP_E_FILTER_NOT_FOUND || rc == FWP_E_SUBLAYER_NOT_FOUND {
            return Ok(());
        }
        check(rc, "removing a firewall rule")
    }

    /// Drops everything forwarded from or to the hotspot adapters. Call this as soon as the hotspot is up.
    pub fn block_hotspot(&self, hotspot: &[u32]) -> Result<(), String> {
        for (slot, &idx) in hotspot.iter().enumerate().take(SLOTS as usize) {
            let slot = slot as u8;
            let mut from = [if_condition(FWPM_CONDITION_SOURCE_INTERFACE_INDEX, idx)];
            self.add(self.persistent, Kind::BlockFrom, slot, &mut from, FWP_ACTION_BLOCK, 1, true)?;
            let mut to = [if_condition(FWPM_CONDITION_DESTINATION_INTERFACE_INDEX, idx)];
            self.add(self.persistent, Kind::BlockTo, slot, &mut to, FWP_ACTION_BLOCK, 1, true)?;
        }
        Ok(())
    }

    /// Sharing on: hotspot traffic may go to and from `source` (and only there).
    pub fn permit(&self, hotspot: &[u32], source: u32) -> Result<(), String> {
        self.revoke()?;
        for (slot, &idx) in hotspot.iter().enumerate().take(SLOTS as usize) {
            let slot = slot as u8;
            let mut out = [
                if_condition(FWPM_CONDITION_SOURCE_INTERFACE_INDEX, idx),
                if_condition(FWPM_CONDITION_DESTINATION_INTERFACE_INDEX, source),
            ];
            self.add(self.dynamic, Kind::PermitOut, slot, &mut out, FWP_ACTION_PERMIT, 5, false)?;
            let mut back = [
                if_condition(FWPM_CONDITION_SOURCE_INTERFACE_INDEX, source),
                if_condition(FWPM_CONDITION_DESTINATION_INTERFACE_INDEX, idx),
            ];
            self.add(self.dynamic, Kind::PermitIn, slot, &mut back, FWP_ACTION_PERMIT, 5, false)?;
        }
        Ok(())
    }

    /// Sharing off (paused): only the blocks remain.
    pub fn revoke(&self) -> Result<(), String> {
        for slot in 0..SLOTS {
            self.remove(self.dynamic, Kind::PermitOut, slot)?;
            self.remove(self.dynamic, Kind::PermitIn, slot)?;
        }
        Ok(())
    }

    /// Removes every rule Airhop made, including the blocks and the layer (hotspot stopped, or leftovers
    /// from a crashed run).
    pub fn clear_all(&self) -> Result<(), String> {
        let mut first_err = None;
        let mut note = |r: Result<(), String>| {
            if let Err(e) = r {
                first_err.get_or_insert(e);
            }
        };
        note(self.revoke());
        for slot in 0..SLOTS {
            note(self.remove(self.persistent, Kind::BlockFrom, slot));
            note(self.remove(self.persistent, Kind::BlockTo, slot));
        }
        let rc = unsafe { FwpmSubLayerDeleteByKey0(self.persistent, &SUBLAYER) };
        if rc != FWP_E_SUBLAYER_NOT_FOUND && rc != FWP_E_IN_USE {
            note(check(rc, "removing the firewall layer"));
        }
        first_err.map_or(Ok(()), Err)
    }
}

/// Removes leftover rules from a service that crashed or was killed. Harmless if there are none.
pub fn remove_leftovers() {
    if let Ok(w) = Wfp::open() {
        let _ = w.clear_all();
    }
}
