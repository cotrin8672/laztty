//! Transfer one owned Rune reference to the corresponding windows-rs interface.
use rune_gpu::win_com::{self as rune, ComInterface, DxWrapper};
use windows::{Win32::Graphics::Direct3D11 as win, core::Interface};

pub(super) trait IntoWindowsCom {
    type Windows: Interface;
    fn into_windows(self) -> Self::Windows;
}

macro_rules! bridge {
    ($source:ty, $target:ty) => {
        const _: () = assert!(
            <$source as ComInterface>::IID.to_u128() == <$target as Interface>::IID.to_u128()
        );

        impl IntoWindowsCom for $source {
            type Windows = $target;

            #[allow(
                clippy::disallowed_methods,
                reason = "one owned reference, checked IID"
            )]
            fn into_windows(self) -> Self::Windows {
                // SAFETY: DxWrapper::into_raw transfers ownership without Release;
                // both bindings describe the same COM interface, checked above.
                unsafe { Self::Windows::from_raw(self.into_raw()) }
            }
        }
    };
}

bridge!(rune::ID3D11Device, win::ID3D11Device);
bridge!(rune::ID3D11DeviceContext4, win::ID3D11DeviceContext4);
bridge!(rune::ID3D11Fence, win::ID3D11Fence);
bridge!(rune::ID3D11Texture2D, win::ID3D11Texture2D);

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{ComObject, IUnknown};

    bridge!(rune::ComUnknown, IUnknown);

    #[windows_core::implement()]
    struct Probe;

    #[test]
    fn cloned_reference_returns_to_its_owner() {
        let mut owner = ComObject::new(Probe);
        assert!(owner.get_mut().is_some());
        let unknown = owner.to_interface::<IUnknown>();
        // SAFETY: ComUnknown owns this exact IUnknown reference after into_raw.
        let source = unsafe { rune::ComUnknown::from_raw(unknown.into_raw()) };
        let adopted = source.clone().into_windows();
        assert_eq!(source.as_raw(), adopted.as_raw());
        drop(source);
        assert!(owner.get_mut().is_none());
        drop(adopted);
        assert!(owner.get_mut().is_some());
    }
}
