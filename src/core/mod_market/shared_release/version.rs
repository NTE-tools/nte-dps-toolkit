//! Read neutral resources as data. Product/internal names distinguish slots, not publishers.
use semver::Version;
use std::path::Path;

#[cfg(not(windows))]
pub(super) fn file_version(_: &Path, _: &str) -> Option<Version> {
    None
}

#[cfg(windows)]
pub(super) fn file_version(path: &Path, relative: &str) -> Option<Version> {
    use std::{
        io::{Read, Seek, SeekFrom},
        os::windows::ffi::OsStrExt,
        ptr,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_VER_GET_NEUTRAL, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW,
    };
    let mut f = super::open_plain_file(path, |size| {
        (64..=super::MAX_PROXY_DEPLOYMENT_BYTES as u64).contains(&size)
    })
    .ok()?;
    let mut dos = [0; 64];
    f.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    f.seek(SeekFrom::Start(
        u32::from_le_bytes(dos[60..].try_into().ok()?) as u64,
    ))
    .ok()?;
    let mut pe = [0; 26];
    f.read_exact(&mut pe).ok()?;
    if &pe[..6] != b"PE\0\0\x64\x86" || pe[23] & 0x20 == 0 || pe[24..] != [11, 2] {
        return None;
    }
    let count = u16::from_le_bytes([pe[6], pe[7]]);
    let offset = u16::from_le_bytes([pe[20], pe[21]]);
    if !(1..=96).contains(&count) || offset < 112 {
        return None;
    }
    f.seek(SeekFrom::Current(i64::from(offset) - 2)).ok()?;
    let length = f.metadata().ok()?.len();
    for _ in 0..count {
        let mut section = [0; 40];
        f.read_exact(&mut section).ok()?;
        let size = u32::from_le_bytes(section[16..20].try_into().ok()?);
        let start = u32::from_le_bytes(section[20..24].try_into().ok()?);
        if u64::from(start) + u64::from(size) > length {
            return None;
        }
    }
    let name = Path::new(relative).file_name()?.to_str()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: path is terminated, neutral data is read into an aligned buffer of at least size bytes.
    let size =
        unsafe { GetFileVersionInfoSizeExW(FILE_VER_GET_NEUTRAL, wide.as_ptr(), ptr::null_mut()) };
    if !(1..=1024 * 1024).contains(&size) {
        return None;
    }
    let mut buf = vec![0u32; size.div_ceil(4) as usize];
    // SAFETY: buffer and path remain live through all queries.
    if unsafe {
        GetFileVersionInfoExW(
            FILE_VER_GET_NEUTRAL,
            wide.as_ptr(),
            0,
            size,
            buf.as_mut_ptr().cast(),
        )
    } == 0
    {
        return None;
    }
    let query = |k: &str, unit: usize| -> Option<&[u8]> {
        let key: Vec<_> = k.encode_utf16().chain([0]).collect();
        let mut addr = ptr::null_mut();
        let mut len = 0;
        // SAFETY: arguments are live, the returned range is checked before use.
        if unsafe { VerQueryValueW(buf.as_ptr().cast(), key.as_ptr(), &mut addr, &mut len) } == 0 {
            return None;
        }
        let start = (addr as usize).checked_sub(buf.as_ptr() as usize)?;
        let end = start.checked_add((len as usize).checked_mul(unit)?)?;
        if end > size as usize {
            return None;
        }
        // SAFETY: this view cannot outlive the immutable, initialized buffer.
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size as usize) }
            .get(start..end)
    };
    let fixed = query("\\", 1)?;
    if fixed.len() != 52
        || fixed[..4] != 0xfeef04bdu32.to_le_bytes()
        || fixed[10..14] != [6, 0, 0, 0]
    {
        return None;
    }
    let v = Version::new(
        6,
        u16::from_le_bytes(fixed[8..10].try_into().ok()?) as u64,
        u16::from_le_bytes(fixed[14..16].try_into().ok()?) as u64,
    );
    for (key, want) in [
        ("ProductName", "NTE-UETools"),
        ("InternalName", name),
        ("FileVersion", &format!("{v}.0")),
    ] {
        let got = query(&format!("\\StringFileInfo\\040904b0\\{key}"), 2)?;
        if !got
            .iter()
            .copied()
            .eq(want.encode_utf16().chain([0]).flat_map(u16::to_le_bytes))
        {
            return None;
        }
    }
    Some(v)
}
