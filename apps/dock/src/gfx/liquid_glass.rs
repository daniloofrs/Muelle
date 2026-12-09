//! Direct2D composition effect graph for real Liquid Glass (`GaussianBlur` ->
//! `Saturation` -> `Composite(SOURCE_OVER)` with a `Flood` tint over
//! `CreateHostBackdropBrush`).

use anyhow::{Result, ensure};
use windows::{
    Foundation::{IPropertyValue, PropertyValue},
    Graphics::Effects::{
        IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
    },
    UI::{
        Color,
        Composition::{
            CompositionEffectBrush, CompositionEffectFactory, CompositionEffectFactoryLoadStatus,
            CompositionEffectSourceParameter,
        },
    },
    Win32::{
        Foundation::{E_INVALIDARG, E_NOTIMPL},
        Graphics::Direct2D::{
            CLSID_D2D1Composite, CLSID_D2D1Flood, CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation,
            Common::{D2D1_BORDER_MODE_HARD, D2D1_COMPOSITE_MODE_SOURCE_OVER},
            D2D1_COMPOSITE_PROP_MODE, D2D1_FLOOD_PROP_COLOR,
            D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE,
            D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION,
            D2D1_SATURATION_PROP_SATURATION,
        },
        System::WinRT::Graphics::Direct2D::{
            GRAPHICS_EFFECT_PROPERTY_MAPPING, IGraphicsEffectD2D1Interop,
            IGraphicsEffectD2D1Interop_Impl,
        },
    },
    core::{GUID, HSTRING, Interface, PCWSTR, h, implement},
};

use super::Gfx;

pub(crate) const BACKDROP_PARAM: &HSTRING = h!("backdrop");

pub(crate) fn color_to_d2d_rgba(color: Color) -> [f32; 4] {
    [
        f32::from(color.R) / 255.0,
        f32::from(color.G) / 255.0,
        f32::from(color.B) / 255.0,
        f32::from(color.A) / 255.0,
    ]
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct GaussianBlurEffect {
    blur: f32,
    source: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for GaussianBlurEffect_Impl {}

impl IGraphicsEffect_Impl for GaussianBlurEffect_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(HSTRING::new())
    }

    fn SetName(&self, _name: &HSTRING) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for GaussianBlurEffect_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        if index == D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32 {
            PropertyValue::CreateSingle(self.blur)?.cast()
        } else if index == D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32 {
            PropertyValue::CreateUInt32(D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32)?.cast()
        } else if index == D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32 {
            PropertyValue::CreateUInt32(D2D1_BORDER_MODE_HARD.0 as u32)?.cast()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSource(&self, index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct SaturationEffect {
    saturation: f32,
    source: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for SaturationEffect_Impl {}

impl IGraphicsEffect_Impl for SaturationEffect_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(HSTRING::new())
    }

    fn SetName(&self, _name: &HSTRING) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for SaturationEffect_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1Saturation)
    }

    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        if index == D2D1_SATURATION_PROP_SATURATION.0 as u32 {
            PropertyValue::CreateSingle(self.saturation)?.cast()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSource(&self, index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct FloodEffect {
    color: [f32; 4],
}

impl IGraphicsEffectSource_Impl for FloodEffect_Impl {}

impl IGraphicsEffect_Impl for FloodEffect_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(HSTRING::new())
    }

    fn SetName(&self, _name: &HSTRING) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for FloodEffect_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1Flood)
    }

    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        if index == D2D1_FLOOD_PROP_COLOR.0 as u32 {
            PropertyValue::CreateSingleArray(&self.color)?.cast()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSource(&self, _index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        Err(E_INVALIDARG.into())
    }

    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct CompositeEffect {
    background: IGraphicsEffectSource,
    foreground: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for CompositeEffect_Impl {}

impl IGraphicsEffect_Impl for CompositeEffect_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(HSTRING::new())
    }

    fn SetName(&self, _name: &HSTRING) -> windows::core::Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for CompositeEffect_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1Composite)
    }

    fn GetNamedPropertyMapping(
        &self,
        _name: &PCWSTR,
        _index: *mut u32,
        _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        if index == D2D1_COMPOSITE_PROP_MODE.0 as u32 {
            PropertyValue::CreateUInt32(D2D1_COMPOSITE_MODE_SOURCE_OVER.0 as u32)?.cast()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetSource(&self, index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        match index {
            0 => Ok(self.background.clone()),
            1 => Ok(self.foreground.clone()),
            _ => Err(E_INVALIDARG.into()),
        }
    }

    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(2)
    }
}

impl Gfx {
    fn liquid_glass_factory(
        &self,
        blur: f32,
        saturation: f32,
        tint: Color,
    ) -> Result<CompositionEffectFactory> {
        let backdrop: IGraphicsEffectSource =
            CompositionEffectSourceParameter::Create(BACKDROP_PARAM)?.cast()?;
        let blurred: IGraphicsEffectSource = GaussianBlurEffect {
            blur,
            source: backdrop,
        }
        .into();
        let saturated: IGraphicsEffectSource = SaturationEffect {
            saturation,
            source: blurred,
        }
        .into();
        let flood: IGraphicsEffectSource = FloodEffect {
            color: color_to_d2d_rgba(tint),
        }
        .into();
        let composite: IGraphicsEffect = CompositeEffect {
            background: saturated,
            foreground: flood,
        }
        .into();
        let factory = self.compositor.CreateEffectFactory(&composite)?;
        let status = factory.LoadStatus()?;
        ensure!(
            matches!(
                status,
                CompositionEffectFactoryLoadStatus::Success
                    | CompositionEffectFactoryLoadStatus::Pending
            ),
            "liquid glass effect factory status: {status:?}"
        );
        let extended = factory.ExtendedError()?;
        ensure!(
            extended.is_ok(),
            "liquid glass effect factory error: {extended:?}"
        );
        Ok(factory)
    }

    /// Builds a blurred, saturated, tinted Liquid Glass brush bound to a live
    /// `CreateHostBackdropBrush` source.
    pub fn liquid_glass_brush(
        &self,
        blur: f32,
        saturation: f32,
        tint: Color,
    ) -> Result<CompositionEffectBrush> {
        let factory = self.liquid_glass_factory(blur, saturation, tint)?;
        let brush = factory.CreateBrush()?;
        let host = self.compositor.CreateHostBackdropBrush()?;
        brush.SetSourceParameter(BACKDROP_PARAM, &host)?;
        Ok(brush)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_to_d2d_rgba_maps_argb_bytes_to_rgba_floats() {
        let color = Color {
            A: 51,
            R: 255,
            G: 128,
            B: 0,
        };
        let rgba = color_to_d2d_rgba(color);
        assert!((rgba[0] - 1.0).abs() < 1e-6);
        assert!((rgba[1] - 128.0 / 255.0).abs() < 1e-6);
        assert!((rgba[2] - 0.0).abs() < 1e-6);
        assert!((rgba[3] - 51.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    #[ignore = "Native compositor regression; compiles Direct2D effect graph offscreen"]
    fn liquid_glass_effect_brush_builds_with_host_backdrop() -> Result<()> {
        use windows::Win32::System::WinRT::{
            CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT,
            DispatcherQueueOptions,
        };
        // SAFETY: Private dispatcher queue on this test thread only.
        let _queue = unsafe {
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            })?
        };
        let gfx = Gfx::new()?;
        let tint = Color {
            A: 45,
            R: 16,
            G: 16,
            B: 16,
        };
        let factory = gfx.liquid_glass_factory(12.0, 1.35, tint)?;
        assert!(matches!(
            factory.LoadStatus()?,
            CompositionEffectFactoryLoadStatus::Success
                | CompositionEffectFactoryLoadStatus::Pending
        ));
        assert!(factory.ExtendedError()?.is_ok());
        let brush = gfx.liquid_glass_brush(12.0, 1.35, tint)?;
        assert!(brush.Properties().is_ok());
        Ok(())
    }
}
