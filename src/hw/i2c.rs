//! i2c-dev access with SMBus helpers.

use super::errno;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::time::Duration;

const I2C_SLAVE: u64 = 0x0703;
const I2C_SMBUS: u64 = 0x0720;
const SMBUS_READ: u8 = 1;
const SMBUS_WRITE: u8 = 0;
const SMBUS_QUICK: u32 = 0;
const SMBUS_BYTE: u32 = 1;
const SMBUS_BYTE_DATA: u32 = 2;
const SMBUS_WORD_DATA: u32 = 3;

#[repr(C)]
union SmbusData {
    byte: u8,
    word: u16,
    block: [u8; 34],
}

#[repr(C)]
struct SmbusIoctl {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut SmbusData,
}

/// One device on one bus. Each user opens its own handle; the kernel
/// serialises transfers on the bus.
pub struct I2c {
    file: File,
    pub bus: u32,
    pub addr: u16,
}

impl I2c {
    pub fn open(bus: u32, addr: u16) -> io::Result<I2c> {
        let file = OpenOptions::new().read(true).write(true).open(format!("/dev/i2c-{}", bus))?;
        // SAFETY: plain ioctl on an fd we own, integer argument.
        let r = unsafe { libc::ioctl(file.as_raw_fd(), I2C_SLAVE as libc::Ioctl, addr as libc::c_ulong) };
        if r < 0 {
            return Err(errno());
        }
        Ok(I2c { file, bus, addr })
    }

    fn smbus(&self, rw: u8, command: u8, size: u32, data: &mut SmbusData) -> io::Result<()> {
        let mut args = SmbusIoctl { read_write: rw, command, size, data: data as *mut SmbusData };
        // SAFETY: args and data live for the duration of the call.
        let r = unsafe { libc::ioctl(self.file.as_raw_fd(), I2C_SMBUS as libc::Ioctl, &mut args as *mut SmbusIoctl) };
        if r < 0 {
            Err(errno())
        } else {
            Ok(())
        }
    }

    /// Whether a device answers. Uses a read for the EEPROM-like ranges and a
    /// quick write elsewhere, like i2cdetect does.
    pub fn probe(&self) -> bool {
        let mut d = SmbusData { byte: 0 };
        if (0x30..=0x37).contains(&self.addr) || (0x50..=0x5F).contains(&self.addr) {
            self.smbus(SMBUS_READ, 0, SMBUS_BYTE, &mut d).is_ok()
        } else {
            self.smbus(SMBUS_WRITE, 0, SMBUS_QUICK, &mut d).is_ok()
        }
    }

    pub fn read_byte_data(&self, reg: u8) -> io::Result<u8> {
        let mut d = SmbusData { byte: 0 };
        self.smbus(SMBUS_READ, reg, SMBUS_BYTE_DATA, &mut d)?;
        // SAFETY: the kernel filled the byte member.
        Ok(unsafe { d.byte })
    }

    pub fn write_byte_data(&self, reg: u8, value: u8) -> io::Result<()> {
        let mut d = SmbusData { byte: value };
        self.smbus(SMBUS_WRITE, reg, SMBUS_BYTE_DATA, &mut d)
    }

    /// SMBus word: low byte first on the wire.
    pub fn read_word_data(&self, reg: u8) -> io::Result<u16> {
        let mut d = SmbusData { word: 0 };
        self.smbus(SMBUS_READ, reg, SMBUS_WORD_DATA, &mut d)?;
        // SAFETY: the kernel filled the word member.
        Ok(unsafe { d.word })
    }

    pub fn write_word_data(&self, reg: u8, value: u16) -> io::Result<()> {
        let mut d = SmbusData { word: value };
        self.smbus(SMBUS_WRITE, reg, SMBUS_WORD_DATA, &mut d)
    }

    /// Plain I2C write of `buf` as one message.
    pub fn write(&mut self, buf: &[u8]) -> io::Result<()> {
        let n = self.file.write(buf)?;
        if n != buf.len() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short I2C write"));
        }
        Ok(())
    }

    /// Plain I2C read.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.file.read_exact(buf)
    }

    /// Runs `f` up to `tries` times, sleeping `gap` between attempts. Some
    /// boards NAK while busy (the CH32V003 disables interrupts during its LED DMA).
    pub fn retry<T>(&mut self, tries: u32, gap: Duration, mut f: impl FnMut(&mut I2c) -> io::Result<T>) -> io::Result<T> {
        let mut last = None;
        for i in 0..tries.max(1) {
            match f(self) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    last = Some(e);
                    if i + 1 < tries {
                        std::thread::sleep(gap);
                    }
                }
            }
        }
        Err(last.unwrap())
    }
}
