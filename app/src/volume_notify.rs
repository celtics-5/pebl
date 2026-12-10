//! Core Audio notifications wake the existing volume worker; callbacks never query audio or touch UI.
use windows::{
    Win32::{Foundation::PROPERTYKEY, Media::Audio::{*, Endpoints::*},
        System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED}},
    core::{implement, PCWSTR, Result},
};

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeChanged(Box<dyn Fn() + Send + Sync>);
impl IAudioEndpointVolumeCallback_Impl for VolumeChanged_Impl {
    fn OnNotify(&self, notification: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if notification.is_null() { return Err(windows::core::Error::from(windows::Win32::Foundation::E_POINTER)); }
        (self.0)();
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceChanged(Box<dyn Fn() + Send + Sync>);
impl IMMNotificationClient_Impl for DeviceChanged_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole { (self.0)(); }
        Ok(())
    }
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> { Ok(()) }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> { Ok(()) }
}

pub struct Monitor {
    enumerator: IMMDeviceEnumerator,
    device_events: IMMNotificationClient,
    volume_events: IAudioEndpointVolumeCallback,
    endpoint: Option<IAudioEndpointVolume>,
}
impl Monitor {
    pub fn new(changed: impl Fn() + Send + Sync + 'static, device_changed: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        // SAFETY: constructed on the existing volume worker, whose Core Audio calls share this MTA for its lifetime.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()?; }
        let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let device_events: IMMNotificationClient = DeviceChanged(Box::new(device_changed)).into();
        let volume_events: IAudioEndpointVolumeCallback = VolumeChanged(Box::new(changed)).into();
        // SAFETY: callback objects are retained until their registrations are removed in Drop.
        unsafe { enumerator.RegisterEndpointNotificationCallback(&device_events)?; }
        let mut monitor = Self { enumerator, device_events, volume_events, endpoint: None };
        // No default device is a valid startup state; device notifications will bind it when one appears.
        let _ = monitor.rebind();
        Ok(monitor)
    }

    pub fn rebind(&mut self) -> Result<()> {
        self.unbind();
        // SAFETY: all registration changes happen on the volume worker, outside any callback.
        let endpoint: IAudioEndpointVolume = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)? };
        unsafe { endpoint.RegisterControlChangeNotify(&self.volume_events)?; }
        self.endpoint = Some(endpoint);
        Ok(())
    }

    fn unbind(&mut self) {
        if let Some(endpoint) = self.endpoint.take() {
            // SAFETY: unregister the retained callback before releasing its endpoint.
            unsafe { let _ = endpoint.UnregisterControlChangeNotify(&self.volume_events); }
        }
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        self.unbind();
        // SAFETY: the enumerator and callback remain alive throughout removal of the registration.
        unsafe { let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.device_events); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_wake_worker() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let changed = sender.clone();
        let volume: IAudioEndpointVolumeCallback = VolumeChanged(Box::new(move || { changed.send("read").unwrap(); })).into();
        let devices: IMMNotificationClient = DeviceChanged(Box::new(move || { sender.send("rebind").unwrap(); })).into();
        let mut notification = AUDIO_VOLUME_NOTIFICATION_DATA::default();
        // Exercise the actual COM vtables with synthetic data; never change a real device or its volume.
        unsafe {
            volume.OnNotify(&mut notification).unwrap();
            assert_eq!(receiver.try_recv().unwrap(), "read");
            assert!(volume.OnNotify(std::ptr::null_mut()).is_err());
            devices.OnDefaultDeviceChanged(eCapture, eConsole, PCWSTR::null()).unwrap();
            devices.OnDefaultDeviceChanged(eRender, eMultimedia, PCWSTR::null()).unwrap();
            assert!(receiver.try_recv().is_err());
            // A null default-device id also wakes the worker when the last output disappears.
            devices.OnDefaultDeviceChanged(eRender, eConsole, PCWSTR::null()).unwrap();
            assert_eq!(receiver.try_recv().unwrap(), "rebind");
        }
    }
}
