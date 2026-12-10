use windows::{Foundation::{IPropertyValue, PropertyValue}, Graphics::Effects::{IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl},
    UI::Composition::CompositionEffectSourceParameter,
    Win32::{Foundation::{E_BOUNDS, E_NOTIMPL}, Graphics::Direct2D::CLSID_D2D1GaussianBlur,
        System::WinRT::Graphics::Direct2D::{IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING}},
    core::{implement, GUID, HSTRING, Interface, PCWSTR, Result}};

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
pub struct SoftBlur { pub source: CompositionEffectSourceParameter, pub name: std::sync::Mutex<HSTRING> }
impl IGraphicsEffectSource_Impl for SoftBlur_Impl {}
impl IGraphicsEffect_Impl for SoftBlur_Impl {
    fn Name(&self) -> Result<HSTRING> { Ok(self.name.lock().unwrap_or_else(|e| e.into_inner()).clone()) }
    fn SetName(&self, name: &HSTRING) -> Result<()> { *self.name.lock().unwrap_or_else(|e| e.into_inner()) = name.clone(); Ok(()) }
}
impl IGraphicsEffectD2D1Interop_Impl for SoftBlur_Impl {
    fn GetEffectId(&self) -> Result<GUID> { Ok(CLSID_D2D1GaussianBlur) }
    fn GetNamedPropertyMapping(&self, _: &PCWSTR, _: *mut u32, _: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING) -> Result<()> { Err(E_NOTIMPL.into()) }
    fn GetPropertyCount(&self) -> Result<u32> { Ok(3) }
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        match index {
            0 => PropertyValue::CreateSingle(5.0)?.cast(),
            1 | 2 => PropertyValue::CreateUInt32(1)?.cast(), // balanced optimization, hard (clamped) border
            _ => Err(E_BOUNDS.into()),
        }
    }
    fn GetSourceCount(&self) -> Result<u32> { Ok(1) }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> { if index == 0 { self.source.cast() } else { Err(E_BOUNDS.into()) } }
}
