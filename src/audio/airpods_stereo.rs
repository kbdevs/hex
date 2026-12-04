//! Requests the stereo headset format on the paired AirPods output before
//! opening its microphone. These CoreAudio properties are undocumented.
//! Query support and the current format on each open.

use std::ptr::{self, NonNull};
use std::time::Instant;

use cpal::Device;
use cpal::traits::DeviceTrait;
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectIsPropertySettable,
    AudioObjectPropertyAddress, AudioObjectSetPropertyData,
    kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioDevicePropertyTransportType,
    kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};

use super::hex_microphone::macos_hal::translate_uid_to_device;

const STEREO_SUPPORTED: u32 = u32::from_be_bytes(*b"shsp");
const STEREO_ENABLED: u32 = u32::from_be_bytes(*b"shen");
const BLUETOOTH_FORMAT: u32 = u32::from_be_bytes(*b"btfo");
const FORMAT_KEY: &str = "kBluetoothAudioDevicePropertyFormat";
const AUTOMATIC: i32 = 0;
const STEREO: i32 = 1;

/// Keeps Hex's format request in place for the lifetime of the capture.
pub(super) struct StereoProfile {
    output: AudioObjectID,
    output_uid: String,
    restore: bool,
    pub(super) requested_at: Instant,
}

impl StereoProfile {
    pub(super) fn start(input: &Device) -> Option<Self> {
        let requested_at = Instant::now();
        let input_uid = input.id().ok()?;
        let output_uid = paired_output_uid(input_uid.id())?;
        let output = translate_uid_to_device(&output_uid)?;
        let bluetooth = read_property::<u32>(output, kAudioDevicePropertyTransportType)
            .is_some_and(|transport| {
                transport == kAudioDeviceTransportTypeBluetooth
                    || transport == kAudioDeviceTransportTypeBluetoothLE
            });
        if !bluetooth
            || read_property(output, STEREO_SUPPORTED) != Some(1_u32)
            || read_property(output, STEREO_ENABLED) != Some(1_u32)
        {
            return None;
        }

        let restore = match current_format(output)? {
            STEREO => false,
            AUTOMATIC => {
                let input = translate_uid_to_device(input_uid.id())?;
                if read_property(input, kAudioDevicePropertyDeviceIsRunningSomewhere) != Some(0_u32)
                    || !format_is_writable(output)
                    || !set_format(output, STEREO)
                {
                    return None;
                }
                true
            }
            _ => return None,
        };
        let profile = Self {
            output,
            output_uid,
            restore,
            requested_at,
        };
        (current_format(output) == Some(STEREO)).then_some(profile)
    }
}

impl Drop for StereoProfile {
    fn drop(&mut self) {
        if self.restore
            && translate_uid_to_device(&self.output_uid) == Some(self.output)
            && current_format(self.output) == Some(STEREO)
        {
            set_format(self.output, AUTOMATIC);
        }
    }
}

fn paired_output_uid(input_uid: &str) -> Option<String> {
    let base = input_uid
        .strip_suffix(":input")
        .filter(|base| !base.is_empty())?;
    Some(format!("{base}:output"))
}

fn address(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn read_property<T: Copy + Default>(device: AudioObjectID, selector: u32) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: the HAL writes no more than size bytes to value. The callers
    // use the size and type of the property, either a u32 or a CF object pointer.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&mut address(selector)),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size == size_of::<T>() as u32).then_some(value)
}

fn current_format(device: AudioObjectID) -> Option<i32> {
    let raw = NonNull::new(read_property::<*mut CFType>(device, BLUETOOTH_FORMAT)?)?;
    // SAFETY: a successful btfo read returns an owned Core Foundation object.
    let property = unsafe { CFRetained::from_raw(raw) };
    let dictionary = property.downcast::<CFDictionary>().ok()?;
    // SAFETY: btfo dictionaries use string keys and CF objects as values.
    let dictionary = unsafe { dictionary.cast_unchecked::<CFString, CFType>() };
    let key = CFString::from_str(FORMAT_KEY);
    let number = dictionary.get(&key)?;
    number.downcast_ref::<CFNumber>()?.as_i32()
}

fn format_is_writable(device: AudioObjectID) -> bool {
    let mut writable = 0;
    // SAFETY: both pointers remain valid for the synchronous query.
    let status = unsafe {
        AudioObjectIsPropertySettable(
            device,
            NonNull::from(&mut address(BLUETOOTH_FORMAT)),
            NonNull::from(&mut writable),
        )
    };
    status == 0 && writable != 0
}

fn set_format(device: AudioObjectID, format: i32) -> bool {
    let key = CFString::from_str(FORMAT_KEY);
    let value = CFNumber::new_i32(format);
    let payload = CFDictionary::<CFString, CFNumber>::from_slices(&[&key], &[&value]);
    let raw = CFRetained::as_ptr(&payload);
    // SAFETY: btfo takes a pointer to a CFDictionaryRef. The retained
    // dictionary and its pointer stay alive through the call.
    let status = unsafe {
        AudioObjectSetPropertyData(
            device,
            NonNull::from(&mut address(BLUETOOTH_FORMAT)),
            0,
            ptr::null(),
            size_of_val(&raw) as u32,
            NonNull::from(&raw).cast(),
        )
    };
    if status != 0 {
        tracing::debug!(
            status,
            format,
            "AirPods declined the Bluetooth format request"
        );
    }
    status == 0
}

#[cfg(test)]
mod tests {
    use super::paired_output_uid;

    #[test]
    fn stereo_profile_only_targets_the_matching_output_uid() {
        assert_eq!(
            paired_output_uid("test-headset:input").as_deref(),
            Some("test-headset:output")
        );
        assert_eq!(paired_output_uid("test-headset:output"), None);
        assert_eq!(paired_output_uid("BuiltInMicrophoneDevice"), None);
    }
}
