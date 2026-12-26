use super::*;
use crate::BuiltinExc;

#[cfg(all(not(target_arch = "wasm32"), unix))]
pub(crate) fn process_time_duration() -> Result<std::time::Duration, String> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    if ts.tv_sec < 0 || ts.tv_nsec < 0 {
        return Err("process time before epoch".to_string());
    }
    Ok(std::time::Duration::new(
        ts.tv_sec as u64,
        ts.tv_nsec as u32,
    ))
}

#[cfg(all(not(target_arch = "wasm32"), windows))]
pub(crate) fn process_time_duration() -> Result<std::time::Duration, String> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let handle = unsafe { GetCurrentProcess() };
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let kernel_100ns = ((kernel.dwHighDateTime as u64) << 32) | kernel.dwLowDateTime as u64;
    let user_100ns = ((user.dwHighDateTime as u64) << 32) | user.dwLowDateTime as u64;
    let total_100ns = kernel_100ns.saturating_add(user_100ns);
    let secs = total_100ns / 10_000_000;
    let nanos = (total_100ns % 10_000_000) * 100;
    Ok(std::time::Duration::new(secs, nanos as u32))
}

#[cfg(any(target_arch = "wasm32", not(any(unix, windows))))]
pub(crate) fn process_time_duration() -> Result<std::time::Duration, String> {
    Err("process_time unavailable".to_string())
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeParts {
    pub(crate) year: i32,
    pub(crate) month: i32,
    pub(crate) day: i32,
    pub(crate) hour: i32,
    pub(crate) minute: i32,
    pub(crate) second: i32,
    pub(crate) wday: i32,
    pub(crate) yday: i32,
    pub(crate) isdst: i32,
}

pub(crate) fn time_parts_to_tuple(
    _py: &PyToken<'_>,
    parts: TimeParts,
    zone: &[u8],
    gmtoff: i64,
) -> u64 {
    use molt_runtime_core::OwnedRuntimeValue;
    #[cfg(not(target_arch = "wasm32"))]
    let decoded_zone = {
        let encoding = match crate::builtins::platform::locale_encoding() {
            Ok(value) => value,
            Err(message) => return raise_exception::<u64>(_py, BuiltinExc::RuntimeError, &message),
        };
        match crate::object::ops::decode_bytes_text(&encoding, "surrogateescape", zone) {
            Ok((text, _)) => text,
            Err(error) => return error.raise::<u64>(_py, zone),
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    let zone = decoded_zone.as_slice();
    let zone_ptr = alloc_string(_py, zone);
    if zone_ptr.is_null() {
        return MoltObject::none().bits();
    }
    let zone = unsafe {
        OwnedRuntimeValue::from_owned_bits(_py.core_token(), MoltObject::from_ptr(zone_ptr).bits())
    };
    let offset = crate::builtins::numbers::int_bits_from_i64(_py, gmtoff);
    let offset = unsafe { OwnedRuntimeValue::from_owned_bits(_py.core_token(), offset) };
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let elems = [
        MoltObject::from_int(parts.year as i64).bits(),
        MoltObject::from_int(parts.month as i64).bits(),
        MoltObject::from_int(parts.day as i64).bits(),
        MoltObject::from_int(parts.hour as i64).bits(),
        MoltObject::from_int(parts.minute as i64).bits(),
        MoltObject::from_int(parts.second as i64).bits(),
        MoltObject::from_int(parts.wday as i64).bits(),
        MoltObject::from_int(parts.yday as i64).bits(),
        MoltObject::from_int(parts.isdst as i64).bits(),
        zone.bits(),
        offset.bits(),
    ];
    let tuple_ptr = alloc_tuple(_py, &elems);
    if tuple_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(tuple_ptr).bits()
    }
}

/// Preserve the provider's actual timezone and offset alongside the nine
/// sequence fields. Windows has no tm_zone; CPython uses CRT strftime and the
/// same civil-to-epoch calculation there, rather than OS display-name settings.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn time_tuple_from_tm(
    py: &PyToken<'_>,
    tm: &libc::tm,
    seconds: i64,
    local: bool,
) -> u64 {
    let parts = time_parts_from_tm(tm);
    #[cfg(unix)]
    {
        let _ = (seconds, local);
        if tm.tm_zone.is_null() {
            return raise_exception::<u64>(
                py,
                BuiltinExc::SystemError,
                "native time provider returned no timezone",
            );
        }
        let zone = unsafe { CStr::from_ptr(tm.tm_zone) }.to_bytes();
        time_parts_to_tuple(
            py,
            parts,
            zone,
            molt_codegen_abi::c_width::c_long_to_i64(tm.tm_gmtoff),
        )
    }
    #[cfg(windows)]
    {
        if !local {
            return time_parts_to_tuple(py, parts, b"UTC", 0);
        }
        let mut zone = [0u8; 100];
        let length = unsafe {
            crate::windows_abi::strftime(zone.as_mut_ptr().cast(), zone.len(), c"%Z".as_ptr(), tm)
        };
        time_parts_to_tuple(
            py,
            parts,
            &zone[..length],
            tm_to_epoch_seconds(tm) - seconds,
        )
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn time_parts_from_tm(tm: &libc::tm) -> TimeParts {
    let wday = (tm.tm_wday + 6).rem_euclid(7);
    TimeParts {
        year: tm.tm_year + 1900,
        month: tm.tm_mon + 1,
        day: tm.tm_mday,
        hour: tm.tm_hour,
        minute: tm.tm_min,
        second: tm.tm_sec,
        wday,
        yday: tm.tm_yday + 1,
        isdst: tm.tm_isdst,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn day_of_year(year: i32, month: i32, day: i32) -> i32 {
    const DAYS_BEFORE_MONTH: [[i32; 13]; 2] = [
        [0, 0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334],
        [0, 0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335],
    ];
    let leap = if is_leap_year(year) { 1 } else { 0 };
    let m = month.clamp(1, 12) as usize;
    DAYS_BEFORE_MONTH[leap][m] + day
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn civil_from_days(days: i64) -> (i32, i32, i32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = (yoe + era * 400) as i32;
    let doy = (doe - (365 * yoe + yoe / 4 - yoe / 100)) as i32;
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1);
    let m = (mp + if mp < 10 { 3 } else { -9 });
    if m <= 2 {
        y += 1;
    }
    (y, m, d)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn time_parts_from_epoch_utc(secs: i64) -> TimeParts {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3600) as i32;
    let minute = ((rem % 3600) / 60) as i32;
    let second = (rem % 60) as i32;
    let (year, month, day) = civil_from_days(days);
    let yday = day_of_year(year, month, day);
    let wday = ((days + 3).rem_euclid(7)) as i32;
    TimeParts {
        year,
        month,
        day,
        hour,
        minute,
        second,
        wday,
        yday,
        isdst: 0,
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn timezone_west_wasm() -> Result<i64, String> {
    let offset = unsafe { crate::molt_time_timezone_host() };
    if offset == i64::MIN {
        return Err("timezone unavailable".to_string());
    }
    Ok(offset)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn local_offset_west_wasm(secs: i64) -> Result<i64, String> {
    let offset = unsafe { crate::molt_time_local_offset_host(secs) };
    if offset == i64::MIN {
        return Err("localtime failed".to_string());
    }
    Ok(offset)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn tzname_label_wasm(which: i32) -> Result<String, String> {
    let mut buf = vec![0u8; 256];
    let mut out_len: u32 = 0;
    let status = unsafe {
        crate::molt_time_tzname_host(
            which,
            buf.as_mut_ptr() as u32,
            buf.len() as u32,
            (&mut out_len as *mut u32) as u32,
        )
    };
    if status != 0 {
        return Err("tzname unavailable".to_string());
    }
    let out_len = usize::try_from(out_len).map_err(|_| "tzname unavailable".to_string())?;
    if out_len > buf.len() {
        return Err("tzname unavailable".to_string());
    }
    buf.truncate(out_len);
    String::from_utf8(buf).map_err(|_| "tzname unavailable".to_string())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn tzname_wasm() -> Result<(String, String), String> {
    let std_name = tzname_label_wasm(0)?;
    let dst_name = tzname_label_wasm(1)?;
    Ok((std_name, dst_name))
}

#[cfg(any(unix, target_arch = "wasm32"))]
pub(crate) fn current_epoch_secs_i64() -> Result<i64, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "system time before epoch".to_string())?;
    Ok(i64::try_from(now.as_secs()).unwrap_or(i64::MAX))
}

pub(crate) fn parse_time_seconds(_py: &PyToken<'_>, secs_bits: u64) -> Result<i64, u64> {
    let obj = obj_from_bits(secs_bits);
    if obj.is_none() {
        let now = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(now) => now,
            Err(_) => {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::OSError,
                    "system time before epoch",
                ));
            }
        };
        let secs = now.as_secs();
        let secs = i64::try_from(secs).unwrap_or(i64::MAX);
        return Ok(secs);
    }
    let Some(val) = to_f64(obj) else {
        let type_name = crate::object::ops::protocol_type_name(_py, secs_bits, 200);
        let msg = format!("an integer is required (got type {type_name})");
        return Err(raise_exception::<_>(_py, BuiltinExc::TypeError, &msg));
    };
    if !val.is_finite() {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::OverflowError,
            "timestamp out of range for platform time_t",
        ));
    }
    let secs = val.trunc();
    let (min, max) = time_t_bounds();
    if secs < min as f64 || secs > max as f64 {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::OverflowError,
            "timestamp out of range for platform time_t",
        ));
    }
    Ok(secs as i64)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn time_t_bounds() -> (i128, i128) {
    let size = std::mem::size_of::<libc::time_t>();
    if size == 4 {
        (i32::MIN as i128, i32::MAX as i128)
    } else {
        (i64::MIN as i128, i64::MAX as i128)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn time_t_bounds() -> (i128, i128) {
    (i64::MIN as i128, i64::MAX as i128)
}

pub(crate) fn days_from_civil(year: i32, month: i32, day: i32) -> i64 {
    let mut y = year as i64;
    let m = month as i64;
    let d = day as i64;
    y -= if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Windows has no `tm_gmtoff`; CPython derives the offset from the civil time.
#[cfg(windows)]
pub(crate) fn tm_to_epoch_seconds(tm: &libc::tm) -> i64 {
    let year = tm.tm_year + 1900;
    let month = tm.tm_mon + 1;
    let day = tm.tm_mday;
    let days = days_from_civil(year, month, day);
    let seconds = (tm.tm_hour as i64) * 3600 + (tm.tm_min as i64) * 60 + (tm.tm_sec as i64);
    days.saturating_mul(86_400).saturating_add(seconds)
}

/// One argument conversion owns the native Unicode view through every later
/// numeric callback and the final libc call. No zone pointer outlives its owner.
pub(crate) struct ParsedTime {
    pub(crate) parts: TimeParts,
    #[cfg(not(windows))]
    zone: Option<crate::object::foreign::NativeObjectOwner>,
    #[cfg(not(windows))]
    gmtoff: std::os::raw::c_long,
}

impl ParsedTime {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn native_tm(&self) -> libc::tm {
        let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
        tm.tm_sec = self.parts.second;
        tm.tm_min = self.parts.minute;
        tm.tm_hour = self.parts.hour;
        tm.tm_mday = self.parts.day;
        tm.tm_mon = self.parts.month.wrapping_sub(1);
        tm.tm_year = self.parts.year - 1900;
        tm.tm_wday = (self.parts.wday + 1).rem_euclid(7);
        tm.tm_yday = self.parts.yday.wrapping_sub(1);
        tm.tm_isdst = self.parts.isdst;
        #[cfg(unix)]
        {
            tm.tm_gmtoff = self.gmtoff;
            if let Some(zone) = &self.zone {
                // parse_time_argument has already created and validated this
                // immutable cached UTF-8 view before the offset callback.
                // Darwin declares tm_zone mutable; Linux declares it const.
                // libc borrows this already validated view without writing it.
                tm.tm_zone =
                    unsafe { molt_cpython_abi::api::strings::PyUnicode_AsUTF8(zone.as_ptr()) }
                        .cast_mut();
                #[cfg(all(target_os = "linux", target_env = "musl"))]
                unsafe {
                    // musl accepts only its own zone pointers. Match the same
                    // provider-owned UTC/local strings as CPython gettmarg;
                    // no process registry or copied timezone state is needed.
                    unsafe extern "C" {
                        static mut tzname: [*mut libc::c_char; 2];
                    }
                    let epoch: libc::time_t = 0;
                    let mut utc = std::mem::zeroed::<libc::tm>();
                    let utc_ptr = if libc::gmtime_r(&epoch, &mut utc).is_null() {
                        std::ptr::null()
                    } else {
                        utc.tm_zone
                    };
                    for candidate in [utc_ptr, tzname[0].cast_const(), tzname[1].cast_const()] {
                        if !candidate.is_null() && libc::strcmp(tm.tm_zone, candidate) == 0 {
                            tm.tm_zone = candidate;
                            break;
                        }
                    }
                }
            }
        }
        tm
    }

    fn check_ranges(&mut self, py: &PyToken<'_>) -> Result<(), u64> {
        let p = &mut self.parts;
        if p.month == 0 {
            p.month = 1;
        }
        if p.day == 0 {
            p.day = 1;
        }
        if p.yday == 0 {
            p.yday = 1;
        }
        let error = if !(1..=12).contains(&p.month) {
            Some("month out of range")
        } else if !(1..=31).contains(&p.day) {
            Some("day of month out of range")
        } else if !(0..=23).contains(&p.hour) {
            Some("hour out of range")
        } else if !(0..=59).contains(&p.minute) {
            Some("minute out of range")
        } else if !(0..=61).contains(&p.second) {
            Some("seconds out of range")
        } else if p.wday < 0 {
            Some("day of week out of range")
        } else if !(1..=366).contains(&p.yday) {
            Some("day of year out of range")
        } else {
            None
        };
        if let Some(message) = error {
            return Err(raise_exception(py, BuiltinExc::ValueError, message));
        }
        Ok(())
    }
}

/// CPython gettmarg: nine required C-int conversions, then exact struct_time
/// extension fields, then the caller-specific range check. mktime normalizes
/// calendar fields instead of using checktm.
pub(crate) fn parse_time_argument(
    py: &PyToken<'_>,
    bits: u64,
    operation: &str,
    check: bool,
) -> Result<ParsedTime, u64> {
    #[cfg(not(windows))]
    use crate::object::foreign::{NativeObjectOwner, retire_native_reference};
    #[cfg(not(windows))]
    use molt_cpython_abi::{
        api::{errors, numbers, strings},
        bridge::GLOBAL_BRIDGE,
    };
    let Some(ptr) = obj_from_bits(bits)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_TUPLE })
    else {
        return Err(raise_exception(
            py,
            BuiltinExc::TypeError,
            "Tuple or struct_time argument required",
        ));
    };
    let Some(fields) = (unsafe { crate::object::seq_access::pin_tuple(py, ptr) }) else {
        return Err(MoltObject::none().bits());
    };
    if fields.len() != 9 {
        return Err(raise_exception(
            py,
            BuiltinExc::TypeError,
            &format!("{operation}(): illegal time tuple argument"),
        ));
    }
    let mut values = [0i32; 9];
    for (index, value) in values.iter_mut().enumerate() {
        let Some(converted) = crate::builtins::numbers::index_c_int_from_obj(py, fields[index])
        else {
            return Err(MoltObject::none().bits());
        };
        *value = converted;
    }
    if values[0] < i32::MIN + 1900 {
        return Err(raise_exception(
            py,
            BuiltinExc::OverflowError,
            "year out of range",
        ));
    }
    // C gettmarg applies remainder before checktm. -1 denotes Sunday; more
    // negative remainders are invalid, while positive weekdays wrap modulo 7.
    let c_wday = values[6].wrapping_add(1) % 7;
    let mut result = ParsedTime {
        parts: TimeParts {
            year: values[0],
            month: values[1],
            day: values[2],
            hour: values[3],
            minute: values[4],
            second: values[5],
            wday: if c_wday < 0 { -1 } else { (c_wday + 6) % 7 },
            yday: values[7],
            isdst: values[8],
        },
        #[cfg(not(windows))]
        zone: None,
        #[cfg(not(windows))]
        gmtoff: 0,
    };
    #[cfg(not(windows))]
    if let Some((zone_bits, offset_bits)) =
        unsafe { crate::builtins::structseq::time_fields(py, ptr) }
    {
        if !obj_from_bits(zone_bits).is_none() {
            let zone = unsafe {
                NativeObjectOwner::from_owned(GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(zone_bits))
            };
            if zone.as_ptr().is_null() {
                retire_native_reference(|| ());
                return Err(MoltObject::none().bits());
            }
            let text = unsafe { strings::PyUnicode_AsUTF8(zone.as_ptr()) };
            if text.is_null() {
                retire_native_reference(|| ());
                return Err(MoltObject::none().bits());
            }
            result.zone = Some(zone);
        }
        if !obj_from_bits(offset_bits).is_none() {
            let offset = unsafe {
                NativeObjectOwner::from_owned(
                    GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(offset_bits),
                )
            };
            if offset.as_ptr().is_null() {
                retire_native_reference(|| ());
                return Err(MoltObject::none().bits());
            }
            result.gmtoff = unsafe { numbers::PyLong_AsLong(offset.as_ptr()) };
            if unsafe { !errors::PyErr_Occurred().is_null() } {
                retire_native_reference(|| ());
                return Err(MoltObject::none().bits());
            }
        }
    }
    if check {
        result.check_ranges(py)?;
    }
    Ok(result)
}

pub(crate) fn asctime_from_parts(parts: TimeParts) -> Result<String, String> {
    const WEEKDAY_ABBR: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTH_ABBR: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if !(0..=6).contains(&parts.wday)
        || !(1..=12).contains(&parts.month)
        || !(1..=31).contains(&parts.day)
    {
        return Err("time tuple elements out of range".to_string());
    }
    let wday = WEEKDAY_ABBR[parts.wday as usize];
    let month = MONTH_ABBR[(parts.month - 1) as usize];
    Ok(format!(
        "{wday} {month} {:2} {:02}:{:02}:{:02} {:04}",
        parts.day, parts.hour, parts.minute, parts.second, parts.year
    ))
}

pub(crate) fn parse_timegm_tuple(
    _py: &PyToken<'_>,
    tuple_bits: u64,
) -> Result<(i32, i32, i32, i32, i32, i32), u64> {
    let obj = obj_from_bits(tuple_bits);
    let Some(ptr) = obj.as_ptr() else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "Tuple or struct_time argument required",
        ));
    };
    unsafe {
        if object_type_id(ptr) != TYPE_ID_TUPLE {
            return Err(raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "Tuple or struct_time argument required",
            ));
        }
        let Some(elems) = crate::object::seq_access::pin_tuple(_py, ptr) else {
            return Err(MoltObject::none().bits());
        };
        if elems.len() < 6 {
            let msg = format!(
                "not enough values to unpack (expected 6, got {})",
                elems.len()
            );
            return Err(raise_exception::<_>(_py, BuiltinExc::ValueError, &msg));
        }
        let mut vals = [0i64; 6];
        for (idx, slot) in vals.iter_mut().enumerate() {
            let bits = elems[idx];
            let Some(val) = to_i64(obj_from_bits(bits)) else {
                let type_name = crate::object::ops::protocol_type_name(_py, bits, 200);
                let msg = format!("an integer is required (got type {type_name})");
                return Err(raise_exception::<_>(_py, BuiltinExc::TypeError, &msg));
            };
            if val < i32::MIN as i64 || val > i32::MAX as i64 {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "timegm(): argument out of range",
                ));
            }
            *slot = val;
        }
        Ok((
            vals[0] as i32,
            vals[1] as i32,
            vals[2] as i32,
            vals[3] as i32,
            vals[4] as i32,
            vals[5] as i32,
        ))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn localtime_tm(secs: libc::time_t) -> Result<libc::tm, String> {
    #[cfg(unix)]
    unsafe {
        let mut out = std::mem::zeroed::<libc::tm>();
        if libc::localtime_r(&secs as *const libc::time_t, &mut out).is_null() {
            return Err("localtime failed".to_string());
        }
        Ok(out)
    }
    #[cfg(windows)]
    unsafe {
        let mut out = std::mem::zeroed::<libc::tm>();
        let rc = libc::localtime_s(&mut out as *mut libc::tm, &secs as *const libc::time_t);
        if rc != 0 {
            return Err("localtime failed".to_string());
        }
        Ok(out)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn gmtime_tm(secs: libc::time_t) -> Result<libc::tm, String> {
    #[cfg(unix)]
    unsafe {
        let mut out = std::mem::zeroed::<libc::tm>();
        if libc::gmtime_r(&secs as *const libc::time_t, &mut out).is_null() {
            return Err("gmtime failed".to_string());
        }
        Ok(out)
    }
    #[cfg(windows)]
    unsafe {
        let mut out = std::mem::zeroed::<libc::tm>();
        let rc = libc::gmtime_s(&mut out as *mut libc::tm, &secs as *const libc::time_t);
        if rc != 0 {
            return Err("gmtime failed".to_string());
        }
        Ok(out)
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn strftime_wasm(format: &str, value: &ParsedTime) -> Result<String, String> {
    let parts = value.parts;
    const WEEKDAY_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const WEEKDAY_LONG: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    const MONTH_SHORT: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const MONTH_LONG: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];

    fn push_num(out: &mut String, val: i32, width: usize, pad: char) {
        let mut buf = [pad as u8; 12];
        let mut idx = buf.len();
        let mut n = val.unsigned_abs();
        if n == 0 {
            idx -= 1;
            buf[idx] = b'0';
        } else {
            while n > 0 {
                let digit = (n % 10) as u8;
                idx -= 1;
                buf[idx] = b'0' + digit;
                n /= 10;
            }
        }
        let len = buf.len() - idx;
        let needed = width.saturating_sub(len + if val < 0 { 1 } else { 0 });
        for _ in 0..needed {
            out.push(pad);
        }
        if val < 0 {
            out.push('-');
        }
        out.push_str(std::str::from_utf8(&buf[idx..]).unwrap_or("0"));
    }

    fn jan1_wday_mon0(yday: i32, wday_mon0: i32) -> i32 {
        let offset = (yday - 1).rem_euclid(7);
        (wday_mon0 - offset).rem_euclid(7)
    }

    fn week_number_sun(yday: i32, jan1_wday_mon0: i32) -> i32 {
        let jan1_sun0 = (jan1_wday_mon0 + 1).rem_euclid(7);
        let first_sunday = 1 + (7 - jan1_sun0).rem_euclid(7);
        if yday < first_sunday {
            0
        } else {
            1 + (yday - first_sunday) / 7
        }
    }

    fn week_number_mon(yday: i32, jan1_wday_mon0: i32) -> i32 {
        let first_monday = 1 + (7 - jan1_wday_mon0).rem_euclid(7);
        if yday < first_monday {
            0
        } else {
            1 + (yday - first_monday) / 7
        }
    }

    fn weeks_in_year(year: i32, jan1_wday_mon0: i32) -> i32 {
        let jan1_mon1 = jan1_wday_mon0 + 1;
        if jan1_mon1 == 4 || (is_leap_year(year) && jan1_mon1 == 3) {
            53
        } else {
            52
        }
    }

    fn iso_week_date(year: i32, yday: i32, wday_mon0: i32) -> (i32, i32, i32) {
        let weekday = wday_mon0 + 1;
        let mut week = (yday - weekday + 10) / 7;
        let jan1_wday = jan1_wday_mon0(yday, wday_mon0);
        let mut iso_year = year;
        let max_week = weeks_in_year(year, jan1_wday);
        if week < 1 {
            iso_year -= 1;
            let prev_days = if is_leap_year(iso_year) { 366 } else { 365 };
            let prev_jan1 = (jan1_wday - (prev_days % 7)).rem_euclid(7);
            week = weeks_in_year(iso_year, prev_jan1);
        } else if week > max_week {
            iso_year += 1;
            week = 1;
        }
        (iso_year, week, weekday)
    }

    let mut out = String::with_capacity(format.len() + 16);
    let mut iter = format.chars();
    while let Some(ch) = iter.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(spec) = iter.next() else {
            out.push('%');
            break;
        };
        match spec {
            '%' => out.push('%'),
            'a' => out.push_str(WEEKDAY_SHORT[parts.wday as usize]),
            'A' => out.push_str(WEEKDAY_LONG[parts.wday as usize]),
            'b' | 'h' => out.push_str(MONTH_SHORT[(parts.month - 1) as usize]),
            'B' => out.push_str(MONTH_LONG[(parts.month - 1) as usize]),
            'C' => {
                let century = parts.year.div_euclid(100);
                push_num(&mut out, century, 2, '0');
            }
            'd' => push_num(&mut out, parts.day, 2, '0'),
            'e' => push_num(&mut out, parts.day, 2, ' '),
            'H' => push_num(&mut out, parts.hour, 2, '0'),
            'I' => {
                let mut hour = parts.hour % 12;
                if hour == 0 {
                    hour = 12;
                }
                push_num(&mut out, hour, 2, '0');
            }
            'k' => push_num(&mut out, parts.hour, 2, ' '),
            'l' => {
                let mut hour = parts.hour % 12;
                if hour == 0 {
                    hour = 12;
                }
                push_num(&mut out, hour, 2, ' ');
            }
            'j' => push_num(&mut out, parts.yday, 3, '0'),
            'm' => push_num(&mut out, parts.month, 2, '0'),
            'M' => push_num(&mut out, parts.minute, 2, '0'),
            'p' => out.push_str(if parts.hour < 12 { "AM" } else { "PM" }),
            'S' => push_num(&mut out, parts.second, 2, '0'),
            'U' => {
                let jan1 = jan1_wday_mon0(parts.yday, parts.wday);
                let week = week_number_sun(parts.yday, jan1);
                push_num(&mut out, week, 2, '0');
            }
            'W' => {
                let jan1 = jan1_wday_mon0(parts.yday, parts.wday);
                let week = week_number_mon(parts.yday, jan1);
                push_num(&mut out, week, 2, '0');
            }
            'w' => {
                let wday_sun0 = (parts.wday + 1).rem_euclid(7);
                push_num(&mut out, wday_sun0, 1, '0');
            }
            'u' => {
                let wday_mon1 = parts.wday + 1;
                push_num(&mut out, wday_mon1, 1, '0');
            }
            'x' => {
                push_num(&mut out, parts.month, 2, '0');
                out.push('/');
                push_num(&mut out, parts.day, 2, '0');
                out.push('/');
                let yy = parts.year.rem_euclid(100);
                push_num(&mut out, yy, 2, '0');
            }
            'X' => {
                push_num(&mut out, parts.hour, 2, '0');
                out.push(':');
                push_num(&mut out, parts.minute, 2, '0');
                out.push(':');
                push_num(&mut out, parts.second, 2, '0');
            }
            'y' => {
                let yy = parts.year.rem_euclid(100);
                push_num(&mut out, yy, 2, '0');
            }
            'Y' => push_num(&mut out, parts.year, 4, '0'),
            'Z' => {
                if let Some(zone) = &value.zone {
                    let text =
                        unsafe { molt_cpython_abi::api::strings::PyUnicode_AsUTF8(zone.as_ptr()) };
                    // The cached view was validated before all offset callbacks.
                    let text = unsafe { CStr::from_ptr(text) }.to_str().unwrap();
                    out.push_str(text);
                } else if parts.isdst >= 0 {
                    out.push_str(&tzname_label_wasm(i32::from(parts.isdst > 0))?);
                }
            }
            'z' => {
                if parts.isdst >= 0 {
                    let offset = value.gmtoff as i64;
                    out.push(if offset < 0 { '-' } else { '+' });
                    let minutes = offset.unsigned_abs() / 60;
                    out.push_str(&format!("{:02}{:02}", minutes / 60, minutes % 60));
                }
            }
            'c' => {
                out.push_str(WEEKDAY_SHORT[parts.wday as usize]);
                out.push(' ');
                out.push_str(MONTH_SHORT[(parts.month - 1) as usize]);
                out.push(' ');
                push_num(&mut out, parts.day, 2, ' ');
                out.push(' ');
                push_num(&mut out, parts.hour, 2, '0');
                out.push(':');
                push_num(&mut out, parts.minute, 2, '0');
                out.push(':');
                push_num(&mut out, parts.second, 2, '0');
                out.push(' ');
                push_num(&mut out, parts.year, 4, '0');
            }
            'D' => {
                push_num(&mut out, parts.month, 2, '0');
                out.push('/');
                push_num(&mut out, parts.day, 2, '0');
                out.push('/');
                let yy = parts.year.rem_euclid(100);
                push_num(&mut out, yy, 2, '0');
            }
            'F' => {
                push_num(&mut out, parts.year, 4, '0');
                out.push('-');
                push_num(&mut out, parts.month, 2, '0');
                out.push('-');
                push_num(&mut out, parts.day, 2, '0');
            }
            'R' => {
                push_num(&mut out, parts.hour, 2, '0');
                out.push(':');
                push_num(&mut out, parts.minute, 2, '0');
            }
            'r' => {
                let mut hour = parts.hour % 12;
                if hour == 0 {
                    hour = 12;
                }
                push_num(&mut out, hour, 2, '0');
                out.push(':');
                push_num(&mut out, parts.minute, 2, '0');
                out.push(':');
                push_num(&mut out, parts.second, 2, '0');
                out.push(' ');
                out.push_str(if parts.hour < 12 { "AM" } else { "PM" });
            }
            'T' => {
                push_num(&mut out, parts.hour, 2, '0');
                out.push(':');
                push_num(&mut out, parts.minute, 2, '0');
                out.push(':');
                push_num(&mut out, parts.second, 2, '0');
            }
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'G' | 'g' | 'V' => {
                let (iso_year, iso_week, _) = iso_week_date(parts.year, parts.yday, parts.wday);
                match spec {
                    'G' => push_num(&mut out, iso_year, 4, '0'),
                    'g' => {
                        let yy = iso_year.rem_euclid(100);
                        push_num(&mut out, yy, 2, '0');
                    }
                    _ => push_num(&mut out, iso_week, 2, '0'),
                }
            }
            _ => {
                return Err(format!("unsupported strftime directive %{spec}"));
            }
        }
    }
    Ok(out)
}

/// What `localtime` reports for one instant: `tm_gmtoff` (seconds east of UTC)
/// and `tm_zone`.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalZone {
    pub(crate) utc_offset_east: i64,
    pub(crate) label: String,
}

/// The `time` module's zone constants.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZoneProfile {
    pub(crate) timezone: i64,
    pub(crate) altzone: i64,
    pub(crate) daylight: i64,
    pub(crate) tzname: (String, String),
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ZoneProfileError {
    /// `localtime` failed at a sample instant.
    Localtime(String),
    /// A sampled offset is beyond 48 hours (CPython raises `RuntimeError`).
    InvalidOffset,
}

#[cfg(unix)]
impl ZoneProfileError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Localtime(message) => message.clone(),
            Self::InvalidOffset => "invalid GMT offset".to_string(),
        }
    }
}

#[cfg(unix)]
const ZONE_SAMPLE_YEAR_SECONDS: i64 = (365 * 24 + 6) * 3600;
#[cfg(unix)]
const MAX_ZONE_OFFSET_SECONDS: i64 = 48 * 3600;
#[cfg(unix)]
const ZONE_NAME_MAX_BYTES: usize = 9;

#[cfg(unix)]
fn sampled_zone_name(label: &str) -> String {
    let bytes = label.as_bytes();
    String::from_utf8_lossy(&bytes[..bytes.len().min(ZONE_NAME_MAX_BYTES)]).into_owned()
}

/// CPython's `init_timezone` (`Modules/timemodule.c`, unchanged from 3.12 to
/// 3.14) on builds without a `tzname` declaration: every Unix
/// python-build-standalone and WASI build. It samples `localtime` at the start
/// of the current sample year and half a year later, swaps the two for the
/// southern hemisphere, and keeps at most nine bytes of each zone name.
#[cfg(unix)]
pub(crate) fn zone_profile_from_samples(
    now: i64,
    mut sample: impl FnMut(i64) -> Result<LocalZone, String>,
) -> Result<ZoneProfile, ZoneProfileError> {
    let jan_t = (now / ZONE_SAMPLE_YEAR_SECONDS) * ZONE_SAMPLE_YEAR_SECONDS;
    let jan = sample(jan_t).map_err(ZoneProfileError::Localtime)?;
    let jul = sample(jan_t + ZONE_SAMPLE_YEAR_SECONDS / 2).map_err(ZoneProfileError::Localtime)?;
    let janzone = -jan.utc_offset_east;
    let julyzone = -jul.utc_offset_east;
    let admitted = -MAX_ZONE_OFFSET_SECONDS..=MAX_ZONE_OFFSET_SECONDS;
    if !admitted.contains(&janzone) || !admitted.contains(&julyzone) {
        return Err(ZoneProfileError::InvalidOffset);
    }
    let jan_name = sampled_zone_name(&jan.label);
    let july_name = sampled_zone_name(&jul.label);
    let daylight = i64::from(janzone != julyzone);
    Ok(if janzone < julyzone {
        // DST is reversed in the southern hemisphere.
        ZoneProfile {
            timezone: julyzone,
            altzone: janzone,
            daylight,
            tzname: (july_name, jan_name),
        }
    } else {
        ZoneProfile {
            timezone: janzone,
            altzone: julyzone,
            daylight,
            tzname: (jan_name, july_name),
        }
    })
}

/// `localtime` for one instant, as CPython's `get_zone` and `get_gmtoff` read
/// it: a missing `tm_zone` reads as three spaces.
#[cfg(unix)]
pub(crate) fn local_zone(secs: i64) -> Result<LocalZone, String> {
    let tm = localtime_tm(secs as libc::time_t)?;
    let label = if tm.tm_zone.is_null() {
        "   ".to_string()
    } else {
        unsafe { CStr::from_ptr(tm.tm_zone) }
            .to_string_lossy()
            .into_owned()
    };
    Ok(LocalZone {
        utc_offset_east: molt_codegen_abi::c_width::c_long_to_i64(tm.tm_gmtoff),
        label,
    })
}

#[cfg(unix)]
pub(crate) fn zone_profile_native() -> Result<ZoneProfile, String> {
    zone_profile_from_samples(current_epoch_secs_i64()?, local_zone).map_err(|err| err.message())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tzname_native() -> Result<(String, String), String> {
    Ok(zone_profile_native()?.tzname)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn timezone_native() -> Result<i64, String> {
    Ok(zone_profile_native()?.timezone)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn daylight_native() -> Result<i64, String> {
    Ok(zone_profile_native()?.daylight)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn altzone_native() -> Result<i64, String> {
    Ok(zone_profile_native()?.altzone)
}

/// CPython on Windows declares `tzname` (`PC/pyconfig.h`) and has no
/// `altzone`, so `init_timezone` takes its declared branch: `altzone` is
/// `timezone - 3600`, and the names are `GetTimeZoneInformation`'s.
#[cfg(windows)]
pub(crate) fn zone_profile_native() -> Result<ZoneProfile, String> {
    use windows_sys::Win32::System::Time::{
        GetTimeZoneInformation, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
    };
    let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let status = unsafe { GetTimeZoneInformation(&mut info as *mut TIME_ZONE_INFORMATION) };
    if status == TIME_ZONE_ID_INVALID {
        return Err("timezone unavailable".to_string());
    }
    let wide_name = |name: &[u16]| {
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        String::from_utf16_lossy(&name[..len])
    };
    let timezone = i64::from(info.Bias + info.StandardBias) * 60;
    Ok(ZoneProfile {
        timezone,
        altzone: timezone - 3600,
        daylight: i64::from(info.DaylightDate.wMonth != 0),
        tzname: (wide_name(&info.StandardName), wide_name(&info.DaylightName)),
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn sample_offset_west_wasm(year: i32, month: i32, day: i32) -> Result<i64, String> {
    let days = days_from_civil(year, month, day);
    let secs = days.saturating_mul(86_400).saturating_add(12 * 3600);
    local_offset_west_wasm(secs)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn daylight_wasm() -> Result<i64, String> {
    let year = time_parts_from_epoch_utc(current_epoch_secs_i64()?).year;
    let jan = sample_offset_west_wasm(year, 1, 1)?;
    let jul = sample_offset_west_wasm(year, 7, 1)?;
    Ok(if jan != jul { 1 } else { 0 })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn altzone_wasm() -> Result<i64, String> {
    let std_offset = timezone_west_wasm()?;
    if daylight_wasm()? == 0 {
        return Ok(std_offset);
    }
    let year = time_parts_from_epoch_utc(current_epoch_secs_i64()?).year;
    let jan = sample_offset_west_wasm(year, 1, 1).unwrap_or(std_offset);
    let jul = sample_offset_west_wasm(year, 7, 1).unwrap_or(std_offset);
    if jan != std_offset && jul == std_offset {
        return Ok(jan);
    }
    if jul != std_offset && jan == std_offset {
        return Ok(jul);
    }
    if jan != jul {
        return Ok(std::cmp::min(jan, jul));
    }
    Ok(jan)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mktime_native(py: &PyToken<'_>, value: &ParsedTime) -> Result<f64, u64> {
    let mut tm = value.native_tm();
    tm.tm_wday = -1;
    #[cfg(windows)]
    let out = unsafe { crate::windows_abi::mktime64(&mut tm) };
    #[cfg(not(windows))]
    let out = unsafe { libc::mktime(&mut tm) };
    if out == -1 && tm.tm_wday == -1 {
        return Err(raise_exception(
            py,
            BuiltinExc::OverflowError,
            "mktime argument out of range",
        ));
    }
    Ok(out as f64)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn mktime_wasm(parts: TimeParts) -> Result<f64, String> {
    let days = days_from_civil(parts.year, parts.month, parts.day);
    let local_secs = days
        .saturating_mul(86_400)
        .saturating_add((parts.hour as i64).saturating_mul(3600))
        .saturating_add((parts.minute as i64).saturating_mul(60))
        .saturating_add(parts.second as i64);
    let std_offset = timezone_west_wasm()?;
    let utc_secs = if parts.isdst > 0 {
        let dst_offset = altzone_wasm().unwrap_or(std_offset);
        local_secs.saturating_add(dst_offset)
    } else if parts.isdst == 0 {
        local_secs.saturating_add(std_offset)
    } else {
        let mut guess = local_secs.saturating_add(std_offset);
        for _ in 0..3 {
            let offset = local_offset_west_wasm(guess).unwrap_or(std_offset);
            let next = local_secs.saturating_add(offset);
            if next == guess {
                break;
            }
            guess = next;
        }
        guess
    };
    Ok(utc_secs as f64)
}

#[cfg(all(test, unix))]
mod zone_profile_tests {
    use super::{LocalZone, ZoneProfile, ZoneProfileError, zone_profile_from_samples};

    const YEAR: i64 = (365 * 24 + 6) * 3600;

    fn zone(utc_offset_east: i64, label: &str) -> LocalZone {
        LocalZone {
            utc_offset_east,
            label: label.to_string(),
        }
    }

    fn profile(jan: LocalZone, jul: LocalZone) -> Result<ZoneProfile, ZoneProfileError> {
        let now = 1_794_000_000;
        let jan_t = (now / YEAR) * YEAR;
        zone_profile_from_samples(now, |t| {
            if t == jan_t {
                Ok(jan.clone())
            } else if t == jan_t + YEAR / 2 {
                Ok(jul.clone())
            } else {
                Err(format!("unexpected sample instant {t}"))
            }
        })
    }

    fn expected(timezone: i64, altzone: i64, daylight: i64, names: (&str, &str)) -> ZoneProfile {
        ZoneProfile {
            timezone,
            altzone,
            daylight,
            tzname: (names.0.to_string(), names.1.to_string()),
        }
    }

    // Expected values are CPython 3.12.16's on macOS and Linux for the same
    // zones (TZ=UTC, America/Chicago, Australia/Sydney, Asia/Kolkata).
    #[test]
    fn matches_cpython_for_zones_without_daylight_saving() {
        assert_eq!(
            profile(zone(0, "UTC"), zone(0, "UTC")),
            Ok(expected(0, 0, 0, ("UTC", "UTC")))
        );
        assert_eq!(
            profile(zone(19_800, "IST"), zone(19_800, "IST")),
            Ok(expected(-19_800, -19_800, 0, ("IST", "IST")))
        );
    }

    #[test]
    fn matches_cpython_north_and_south_of_the_equator() {
        assert_eq!(
            profile(zone(-21_600, "CST"), zone(-18_000, "CDT")),
            Ok(expected(21_600, 18_000, 1, ("CST", "CDT")))
        );
        assert_eq!(
            profile(zone(39_600, "AEDT"), zone(36_000, "AEST")),
            Ok(expected(-36_000, -39_600, 1, ("AEST", "AEDT")))
        );
    }

    #[test]
    fn keeps_nine_bytes_of_a_zone_name_and_refuses_offsets_beyond_two_days() {
        assert_eq!(
            profile(zone(0, "ABCDEFGHIJK"), zone(0, "ABCDEFGHIJK")),
            Ok(expected(0, 0, 0, ("ABCDEFGHI", "ABCDEFGHI")))
        );
        assert_eq!(
            profile(zone(49 * 3600, "X"), zone(0, "Y")),
            Err(ZoneProfileError::InvalidOffset)
        );
    }

    #[test]
    fn a_failed_sample_is_an_error_not_a_default() {
        let failed = zone_profile_from_samples(0, |_| Err("localtime failed".to_string()));
        assert_eq!(
            failed,
            Err(ZoneProfileError::Localtime("localtime failed".to_string()))
        );
    }
}
