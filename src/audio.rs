//! Salidas de audio conectadas, con el identificador que entiende el motor.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
}

/// Lista las salidas en un hilo propio, porque el modo de COM de quien llama puede ser otro.
pub fn outputs() -> Result<Vec<Output>, String> {
    let list = std::thread::spawn(|| {
        // SAFETY: COM queda iniciado mientras viva este hilo, que solo hace esta consulta.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().and_then(|()| list()) }
    });
    list.join().map_err(|_| "consulta interrumpida".to_owned())?.map_err(|error| error.message())
}

/// SAFETY: hace falta haber iniciado COM en este hilo.
unsafe fn list() -> windows::core::Result<Vec<Output>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        // Una salida que se desconecta justo ahora no tiene que ocultar a las demás.
        Ok((0..devices.GetCount()?).filter_map(|index| describe(&devices.Item(index).ok()?).ok()).collect())
    }
}

/// SAFETY: hace falta haber iniciado COM en este hilo.
unsafe fn describe(device: &IMMDevice) -> windows::core::Result<Output> {
    unsafe {
        let raw = device.GetId()?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.as_ptr().cast_const().cast()));
        let name = device.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string();
        Ok(Output { id, name })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cada_salida_tiene_nombre_e_identificador() {
        // Puede no haber ninguna, pero la consulta tiene que andar.
        for output in super::outputs().unwrap() {
            assert!(output.id.starts_with("{0.0.0.") && !output.name.is_empty(), "{output:?}");
        }
    }
}
