//! Thin wrappers around the Linux userspace device interfaces: i2c-dev,
//! spidev, the GPIO character device (uAPI v2) and evdev. No sysfs GPIO, no
//! RPi.GPIO-style memory mapping, no external C libraries.

pub mod gpio;
pub mod i2c;
pub mod input;
pub mod spi;

/// `_IOC` encoding used by the Linux ioctl numbers below.
pub(crate) const fn ioc(dir: u64, ty: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (ty << 8) | nr
}
pub(crate) const IOC_WRITE: u64 = 1;
pub(crate) const IOC_READ: u64 = 2;

pub(crate) fn errno() -> std::io::Error {
    std::io::Error::last_os_error()
}
