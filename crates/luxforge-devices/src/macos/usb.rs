//! The USB link a camera negotiated, read from the IORegistry: facts the kernel already holds, so
//! nothing is sent to the device. It is looked up once a connection, on the device's own thread.
//!
//! `IOKit` is called directly, by the seven functions this needs, rather than through another
//! package.
use crate::DeviceLink;
use objc2_core_foundation::{CFAllocator, CFNumber, CFRetained, CFString, CFType};
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::NonNull,
};

/// `io_object_t`: a mach port name for a kernel IOKit object.
type RawObject = u32;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    /// Consumes one reference to `matching`, whether or not it succeeds.
    fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: *mut c_void,
        existing: *mut RawObject,
    ) -> c_int;
    fn IOIteratorNext(iterator: RawObject) -> RawObject;
    fn IORegistryEntryCreateCFProperty(
        entry: RawObject,
        key: &CFString,
        allocator: Option<&CFAllocator>,
        options: u32,
    ) -> *mut CFType;
    fn IOObjectRelease(object: RawObject) -> c_int;
}

/// One reference to an IOKit object, released on drop.
struct Object(RawObject);

impl Object {
    fn owned(raw: RawObject) -> Option<Self> {
        (raw != 0).then_some(Self(raw))
    }

    fn number(&self, key: &str) -> Option<i64> {
        let key = CFString::from_str(key);
        // SAFETY: the key is a live CFString for the whole call, and the default allocator and no
        // options are always valid; the call only reads the entry.
        let value = unsafe { IORegistryEntryCreateCFProperty(self.0, &key, None, 0) };
        // SAFETY: a property is returned under the Create rule, so a non-null value is a reference
        // this owns.
        let value = unsafe { CFRetained::from_raw(NonNull::new(value)?) };
        value.downcast_ref::<CFNumber>()?.as_i64()
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: this value owns exactly one reference and gives it up once, here.
        unsafe { IOObjectRelease(self.0) };
    }
}

/// The registry's services of `class` and its subclasses. A class this system does not have has
/// none.
fn services(class: &CStr) -> impl Iterator<Item = Object> + use<> {
    let mut iterator = 0;
    // SAFETY: the name is a live C string; a null dictionary is not passed on. The matching call
    // consumes the dictionary and writes one owned iterator to `iterator`. Port 0 is
    // `kIOMainPortDefault`.
    let found = unsafe {
        let matching = IOServiceMatching(class.as_ptr());
        !matching.is_null() && IOServiceGetMatchingServices(0, matching, &mut iterator) == 0
    };
    let iterator = found.then_some(iterator).and_then(Object::owned);
    std::iter::from_fn(move || {
        // SAFETY: a live iterator; the object returned is a reference the caller owns, 0 at the end.
        Object::owned(unsafe { IOIteratorNext(iterator.as_ref()?.0) })
    })
}

/// Megabits per second of the registry's `Device Speed` (`kUSBHostConnectionSpeed`), for a system
/// that does not publish the link's bit rate.
fn speed_class(speed: i64) -> Option<u32> {
    Some(match speed {
        0 => 1,
        1 => 12,
        2 => 480,
        3 => 5_000,
        4 => 10_000,
        5 => 20_000,
        _ => return None,
    })
}

/// The link of the USB device at `location` (`ICDevice.usbLocationID`), or `None` when it is not on
/// USB or the registry does not say.
pub(super) fn link(location: i32) -> Option<DeviceLink> {
    // A location is 32 bits, which the bindings read as signed.
    let location = i64::from(location.cast_unsigned());
    if location == 0 {
        return None;
    }
    let at = |object: &Object| {
        object
            .number("locationID")
            // Published as a 32-bit number, so one past 2^31 reads back negative.
            .map(|value| value & 0xffff_ffff)
    };
    let device = services(c"IOUSBHostDevice").find(|device| at(device) == Some(location))?;
    let mbit_per_s = device
        .number("UsbLinkSpeed")
        .and_then(|bits| u32::try_from(bits / 1_000_000).ok())
        .or_else(|| device.number("Device Speed").and_then(speed_class))?;
    // A location's top byte is its host controller. Its SuperSpeed ports are services of their own
    // beside the USB 2 ones, whether or not anything is on them. On Apple silicon each USB-C port
    // has a controller to itself, so this is the port the cable is in; elsewhere, one of the Mac's.
    let host_superspeed = services(c"AppleUSB30XHCIPort")
        .any(|port| at(&port).is_some_and(|port| port >> 24 == location >> 24));
    Some(DeviceLink {
        mbit_per_s,
        usb_version: device
            .number("bcdUSB")
            .and_then(|version| u16::try_from(version).ok())
            .unwrap_or(0),
        host_superspeed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry is walked and released without a device: no USB device is at location 0 or at
    /// one no controller has.
    #[test]
    fn usb_link_of_no_device_is_none() {
        assert_eq!(link(0), None);
        assert_eq!(link(-1), None);
        assert_eq!(services(c"LuxforgeNoSuchClass").count(), 0);
    }
}
