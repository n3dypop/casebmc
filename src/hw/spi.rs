//! spidev writes (used for WS2812 LEDs).

use super::{errno, ioc, IOC_WRITE};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;

const SPI_MAGIC: u64 = b'k' as u64;
const SPI_IOC_WR_MODE: u64 = ioc(IOC_WRITE, SPI_MAGIC, 1, 1);
const SPI_IOC_WR_BITS_PER_WORD: u64 = ioc(IOC_WRITE, SPI_MAGIC, 3, 1);
const SPI_IOC_WR_MAX_SPEED_HZ: u64 = ioc(IOC_WRITE, SPI_MAGIC, 4, 4);

pub struct Spi {
    file: File,
}

impl Spi {
    pub fn open(path: &str, hz: u32) -> io::Result<Spi> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();
        let mode: u8 = 0;
        let bits: u8 = 8;
        // SAFETY: pointers to locals of the size each ioctl expects.
        unsafe {
            if libc::ioctl(fd, SPI_IOC_WR_MODE as libc::Ioctl, &mode as *const u8) < 0
                || libc::ioctl(fd, SPI_IOC_WR_BITS_PER_WORD as libc::Ioctl, &bits as *const u8) < 0
                || libc::ioctl(fd, SPI_IOC_WR_MAX_SPEED_HZ as libc::Ioctl, &hz as *const u32) < 0
            {
                return Err(errno());
            }
        }
        Ok(Spi { file })
    }

    /// Sends `buf`. spidev limits one transfer to its `bufsiz` (4096 by default).
    pub fn write(&mut self, buf: &[u8]) -> io::Result<()> {
        if buf.len() > 4096 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "SPI frame larger than 4096 bytes"));
        }
        self.file.write_all(buf)
    }
}
