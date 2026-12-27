//! Raw access to a physical drive on Windows.

use std::ffi::CStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::mem::offset_of;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeMmc, BusTypeSd, BusTypeUsb, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_UPDATE_PROPERTIES, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY,
};

use crate::probe::{Disk, SLOT, aligned};

const MAX_PARTITIONS: u32 = 128;

#[derive(PartialEq)]
pub struct Info {
    pub number: u32,
    pub model: String,
    pub serial: String,
    pub size: u64,
    /// USB, SD or MMC.
    pub external: bool,
}

pub struct RawDisk {
    file: File,
    number: u32,
}

fn open(path: &str, access: u32, flags: u32) -> io::Result<File> {
    OpenOptions::new().access_mode(access).custom_flags(flags).open(path)
}

fn ioctl<I, O>(file: &File, code: u32, input: &I, output: &mut O) -> io::Result<()> {
    let mut returned = 0;
    // SAFETY: both pointers are valid for the sizes given; callers only pass plain C data as `O`.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            (&raw const *input).cast(),
            size_of::<I>() as u32,
            (&raw mut *output).cast(),
            size_of::<O>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn size(file: &File) -> io::Result<u64> {
    let mut geometry = DISK_GEOMETRY_EX::default();
    ioctl(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &(), &mut geometry)?;
    Ok(geometry.DiskSize as u64)
}

fn info(file: &File, number: u32) -> io::Result<Info> {
    let mut raw = [0u8; 1024]; // a STORAGE_DEVICE_DESCRIPTOR followed by its strings
    ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &STORAGE_PROPERTY_QUERY::default(), &mut raw)?;
    let field = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
    let text = |at: usize| match field(at) as usize {
        0 => String::new(),
        start => raw
            .get(start..)
            .and_then(|s| CStr::from_bytes_until_nul(s).ok())
            .map_or(String::new(), |s| s.to_string_lossy().trim().to_string()),
    };
    let vendor = text(offset_of!(STORAGE_DEVICE_DESCRIPTOR, VendorIdOffset));
    let product = text(offset_of!(STORAGE_DEVICE_DESCRIPTOR, ProductIdOffset));
    let serial = text(offset_of!(STORAGE_DEVICE_DESCRIPTOR, SerialNumberOffset));
    let bus = field(offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType)) as i32;
    Ok(Info {
        number,
        model: format!("{vendor} {product}").trim().to_string(),
        serial,
        size: size(file)?,
        external: [BusTypeUsb, BusTypeSd, BusTypeMmc].contains(&bus),
    })
}

/// Every drive that has media in it. Needs no administrator rights.
pub fn list() -> Vec<Info> {
    (0..64).filter_map(|n| info(&open(&format!(r"\\.\PhysicalDrive{n}"), 0, 0).ok()?, n).ok()).collect()
}

/// Waits until the drive is unplugged and plugged back in. Its disk number may have changed.
pub fn wait_for_replug(drive: &Info) -> io::Result<RawDisk> {
    let find = || list().into_iter().find(|d| d.model == drive.model && d.serial == drive.serial && d.size == drive.size);
    let pause = || std::thread::sleep(Duration::from_millis(200));
    while find().is_some() {
        pause();
    }
    loop {
        if let Some(back) = find() {
            return RawDisk::open(back.number);
        }
        pause();
    }
}

fn is_system_disk(number: u32) -> io::Result<bool> {
    let drive = std::env::var("SystemDrive").unwrap_or("C:".into());
    let mut device = STORAGE_DEVICE_NUMBER::default();
    ioctl(&open(&format!(r"\\.\{drive}"), 0, 0)?, IOCTL_STORAGE_GET_DEVICE_NUMBER, &(), &mut device)?;
    Ok(device.DeviceNumber == number)
}

/// One line per partition saying what is on it, to show before erasing.
pub fn contents(number: u32) -> Vec<String> {
    let mut lines = Vec::new();
    for p in 1..=MAX_PARTITIONS {
        match fs::read_dir(format!(r"\\.\Harddisk{number}Partition{p}\")) {
            Ok(entries) => {
                let names: Vec<String> = entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n != "System Volume Information" && n != "$RECYCLE.BIN")
                    .collect();
                let shown = names[..names.len().min(10)].join(", ");
                lines.push(format!("partition {p}: {} files or folders {shown}", names.len()));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => lines.push(format!("partition {p}: unformatted, or not readable by Windows")),
        }
    }
    lines
}

impl RawDisk {
    pub fn open(number: u32) -> io::Result<Self> {
        if is_system_disk(number)? {
            return Err(io::Error::other("refusing to test the drive Windows runs from"));
        }
        let path = format!(r"\\.\PhysicalDrive{number}");
        let probe = open(&path, 0, 0).map_err(|e| match e.kind() {
            ErrorKind::NotFound => io::Error::other(format!("there is no disk {number}")),
            _ => e,
        })?;
        if !info(&probe, number)?.external {
            return Err(io::Error::other("refusing to test an internal drive: only USB, SD and MMC drives are allowed"));
        }
        let flags = FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH;
        let file = open(&path, GENERIC_READ | GENERIC_WRITE, flags).map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => io::Error::other("this needs administrator rights"),
            _ => e,
        })?;
        Ok(RawDisk { file, number })
    }

    pub fn info(&self) -> io::Result<Info> {
        info(&self.file, self.number)
    }

    /// Removes the partitions. Windows blocks writes to mounted volumes, and it would keep showing
    /// partitions whose table the test overwrote: files saved there are lost on the next unplug.
    pub fn clear_partitions(&mut self) -> io::Result<()> {
        let mut volumes = Vec::new(); // closing them releases the locks
        for p in 1..=MAX_PARTITIONS {
            let path = format!(r"\\.\Harddisk{}Partition{p}", self.number);
            let volume = match open(&path, GENERIC_READ | GENERIC_WRITE, 0) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                other => other?,
            };
            let mounted = fs::read_dir(format!(r"{path}\")).is_ok();
            if let Err(e) = ioctl(&volume, FSCTL_LOCK_VOLUME, &(), &mut ())
                && mounted
            {
                return Err(io::Error::other(format!("partition {p} is in use, close whatever has it open ({e})")));
            }
            let dismounted = ioctl(&volume, FSCTL_DISMOUNT_VOLUME, &(), &mut ());
            if mounted {
                dismounted?;
            }
            volumes.push(volume);
        }
        let mut memory = Vec::new();
        let zeros = aligned(&mut memory, SLOT as usize);
        self.write_at(zeros, 0)?;
        // GPT keeps a copy of the table at the end. A fake may refuse this write, but has no copy to lose.
        let _ = self.write_at(zeros, self.size()?.saturating_sub(SLOT));
        ioctl(&self.file, IOCTL_DISK_UPDATE_PROPERTIES, &(), &mut ())
    }
}

impl Disk for RawDisk {
    fn size(&self) -> io::Result<u64> {
        size(&self.file)
    }

    fn read_at(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        match self.file.seek_read(buf, offset)? {
            n if n == buf.len() => Ok(()),
            _ => Err(ErrorKind::UnexpectedEof.into()),
        }
    }

    fn write_at(&mut self, buf: &[u8], offset: u64) -> io::Result<()> {
        match self.file.seek_write(buf, offset)? {
            n if n == buf.len() => Ok(()),
            _ => Err(ErrorKind::WriteZero.into()),
        }
    }
}
