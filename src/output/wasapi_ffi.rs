//! FFI WASAPI : seul fichier Windows de la sortie audio qui contient du code `unsafe`.
//!
//! windows-sys fournit les fonctions et constantes Win32 mais pas les interfaces COM : on
//! déclare ici à la main leurs tables de méthodes (vtables). Un objet COM est un pointeur vers
//! un pointeur de vtable ; chaque méthode reçoit l'objet (`this`) en premier argument.
//! L'ordre des champs DOIT suivre exactement la déclaration du SDK (mmdeviceapi.h,
//! audioclient.h, propsys.h) : les emplacements inutilisés sont gardés en `usize`.
//!
//! Tout ce que ce fichier expose est sûr à appeler : les invariants sont vérifiés ici.

use std::ffi::c_void;
use std::io;
use std::ptr;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, S_FALSE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::Media::Audio::{
    AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_ENDPOINT_CREATE_FAILED, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED, AUDCLNT_E_UNSUPPORTED_FORMAT,
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows_sys::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject,
};
use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
const IID_IAUDIO_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const IID_IAUDIO_RENDER_CLIENT: GUID = GUID::from_u128(0xf294acfc_3146_4483_a7bf_addca7c260e2);
const IID_IAUDIO_CLOCK: GUID = GUID::from_u128(0xcd63314f_3fba_4a1b_812c_ef96358728e7);
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const E_NOTFOUND: HRESULT = 0x8007_0490_u32 as HRESULT;
const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106_u32 as HRESULT;
const STGM_READ: u32 = 0;
const VT_LPWSTR: u16 = 31;
const VT_UI4: u16 = 19;
const CR_SUCCESS: u32 = 0;

pub(super) const STREAMFLAGS_EVENTCALLBACK: u32 = windows_sys::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
pub(super) const STREAMFLAGS_AUTOCONVERTPCM: u32 = windows_sys::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
pub(super) const STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 =
    windows_sys::Win32::Media::Audio::AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

// --- Vtables -------------------------------------------------------------------------------

type Method = usize;

#[repr(C)]
struct IUnknownVtbl {
    query_interface: Method,
    add_ref: Method,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    base: IUnknownVtbl,
    enum_audio_endpoints:
        unsafe extern "system" fn(this: *mut c_void, flow: i32, state_mask: u32, devices: *mut *mut c_void) -> HRESULT,
    get_default_audio_endpoint:
        unsafe extern "system" fn(this: *mut c_void, flow: i32, role: i32, device: *mut *mut c_void) -> HRESULT,
    get_device: unsafe extern "system" fn(this: *mut c_void, id: PCWSTR, device: *mut *mut c_void) -> HRESULT,
    register_endpoint_notification_callback: Method,
    unregister_endpoint_notification_callback: Method,
}

#[repr(C)]
struct IMMDeviceCollectionVtbl {
    base: IUnknownVtbl,
    get_count: unsafe extern "system" fn(this: *mut c_void, count: *mut u32) -> HRESULT,
    item: unsafe extern "system" fn(this: *mut c_void, index: u32, device: *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IMMDeviceVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(
        this: *mut c_void,
        iid: *const GUID,
        context: u32,
        params: *const c_void,
        interface: *mut *mut c_void,
    ) -> HRESULT,
    open_property_store: unsafe extern "system" fn(this: *mut c_void, access: u32, store: *mut *mut c_void) -> HRESULT,
    get_id: unsafe extern "system" fn(this: *mut c_void, id: *mut PWSTR) -> HRESULT,
    get_state: Method,
}

#[repr(C)]
struct IPropertyStoreVtbl {
    base: IUnknownVtbl,
    get_count: Method,
    get_at: Method,
    get_value: unsafe extern "system" fn(this: *mut c_void, key: *const PropertyKey, value: *mut PropVariant) -> HRESULT,
    set_value: Method,
    commit: Method,
}

#[repr(C)]
struct IAudioClientVtbl {
    base: IUnknownVtbl,
    initialize: unsafe extern "system" fn(
        this: *mut c_void,
        share_mode: i32,
        flags: u32,
        buffer_duration: i64,
        periodicity: i64,
        format: *const WAVEFORMATEX,
        session: *const GUID,
    ) -> HRESULT,
    get_buffer_size: unsafe extern "system" fn(this: *mut c_void, frames: *mut u32) -> HRESULT,
    get_stream_latency: Method,
    get_current_padding: unsafe extern "system" fn(this: *mut c_void, frames: *mut u32) -> HRESULT,
    is_format_supported: unsafe extern "system" fn(
        this: *mut c_void,
        share_mode: i32,
        format: *const WAVEFORMATEX,
        closest: *mut *mut WAVEFORMATEX,
    ) -> HRESULT,
    get_mix_format: unsafe extern "system" fn(this: *mut c_void, format: *mut *mut WAVEFORMATEX) -> HRESULT,
    get_device_period: unsafe extern "system" fn(this: *mut c_void, default: *mut i64, minimum: *mut i64) -> HRESULT,
    start: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
    stop: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
    reset: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
    set_event_handle: unsafe extern "system" fn(this: *mut c_void, event: HANDLE) -> HRESULT,
    get_service: unsafe extern "system" fn(this: *mut c_void, iid: *const GUID, service: *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IAudioRenderClientVtbl {
    base: IUnknownVtbl,
    get_buffer: unsafe extern "system" fn(this: *mut c_void, frames: u32, data: *mut *mut u8) -> HRESULT,
    release_buffer: unsafe extern "system" fn(this: *mut c_void, frames: u32, flags: u32) -> HRESULT,
}

#[repr(C)]
struct IAudioClockVtbl {
    base: IUnknownVtbl,
    get_frequency: unsafe extern "system" fn(this: *mut c_void, frequency: *mut u64) -> HRESULT,
    get_position: unsafe extern "system" fn(this: *mut c_void, position: *mut u64, qpc: *mut u64) -> HRESULT,
    get_characteristics: Method,
}

#[repr(C)]
struct PropertyKey {
    fmtid: GUID,
    pid: u32,
}

const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey =
    PropertyKey { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
/// Nom de l'adaptateur (« Fosi Audio K7 », « Realtek(R) Audio »).
const PKEY_DEVICE_INTERFACE_FRIENDLY_NAME: PropertyKey =
    PropertyKey { fmtid: GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822), pid: 2 };
/// Forme de la sortie : haut-parleurs, casque, HDMI…
const PKEY_AUDIO_ENDPOINT_FORM_FACTOR: PropertyKey =
    PropertyKey { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };
/// DEVPKEY_Device_EnumeratorName (même disposition qu'une PROPERTYKEY).
const DEVPKEY_DEVICE_ENUMERATOR_NAME: PropertyKey =
    PropertyKey { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 24 };

// Gestionnaire de configuration : nœud du périphérique derrière une sortie.
#[link(name = "cfgmgr32")]
unsafe extern "system" {
    fn CM_Locate_DevNodeW(node: *mut u32, device_id: *const u16, flags: u32) -> u32;
    fn CM_Get_Parent(parent: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Get_DevNode_PropertyW(node: u32, key: *const PropertyKey, kind: *mut u32, buffer: *mut u8, size: *mut u32, flags: u32) -> u32;
}

/// Énumérateur du nœud parent d'une sortie : « USB », « HDAUDIO », « BTHENUM »…
pub(super) fn endpoint_enumerator(endpoint_id: &str) -> Option<String> {
    let instance: Vec<u16> = format!(r"SWD\MMDEVAPI\{endpoint_id}").encode_utf16().chain([0]).collect();
    let (mut node, mut parent, mut kind) = (0u32, 0u32, 0u32);
    let mut buffer = [0u16; 64];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY : chaîne terminée par 0 et tampons locaux dimensionnés, valides pendant les appels.
    let found = unsafe {
        CM_Locate_DevNodeW(&mut node, instance.as_ptr(), 0) == CR_SUCCESS
            && CM_Get_Parent(&mut parent, node, 0) == CR_SUCCESS
            && CM_Get_DevNode_PropertyW(parent, &DEVPKEY_DEVICE_ENUMERATOR_NAME, &mut kind, buffer.as_mut_ptr().cast(), &mut size, 0)
                == CR_SUCCESS
    };
    if !found {
        return None;
    }
    let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end])).filter(|text| !text.is_empty())
}

/// PROPVARIANT réduit à ce qu'on lit : type, 3 mots réservés, puis la valeur
/// (16 octets en 64 bits, 8 en 32 bits, alignée sur 8).
#[repr(C)]
struct PropVariant {
    vt: u16,
    reserved: [u16; 3],
    value: PropVariantValue,
}

#[repr(C)]
union PropVariantValue {
    wide: PWSTR,
    raw: [usize; 2],
    align: u64,
}

// --- Erreurs -------------------------------------------------------------------------------

/// Code d'échec COM, conservé pour que l'appelant puisse réagir (alignement, format refusé).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Hresult(pub HRESULT);

impl Hresult {
    pub fn is_buffer_not_aligned(self) -> bool {
        self.0 == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED
    }

    pub fn to_io(self, context: &str) -> io::Error {
        let reason = match self.0 {
            AUDCLNT_E_UNSUPPORTED_FORMAT => "format refusé par le périphérique",
            AUDCLNT_E_DEVICE_IN_USE => "périphérique déjà utilisé en mode exclusif par une autre application",
            AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED => "mode exclusif interdit dans les propriétés du périphérique",
            AUDCLNT_E_DEVICE_INVALIDATED => "périphérique débranché ou désactivé",
            AUDCLNT_E_ENDPOINT_CREATE_FAILED => "création du flux impossible",
            AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => "taille de tampon non alignée",
            E_NOTFOUND => "élément introuvable",
            _ => "échec COM",
        };
        let kind = match self.0 {
            AUDCLNT_E_UNSUPPORTED_FORMAT => io::ErrorKind::Unsupported,
            AUDCLNT_E_DEVICE_IN_USE => io::ErrorKind::ResourceBusy,
            E_NOTFOUND => io::ErrorKind::NotFound,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, format!("{context} : {reason} (0x{:08X})", self.0 as u32))
    }
}

fn check(hr: HRESULT) -> Result<(), Hresult> {
    if hr >= 0 { Ok(()) } else { Err(Hresult(hr)) }
}

fn check_io(hr: HRESULT, context: &str) -> io::Result<()> {
    check(hr).map_err(|error| error.to_io(context))
}

// --- Pointeur COM possédé ------------------------------------------------------------------

/// Référence COM possédée : `Release` à la destruction.
struct ComPtr(*mut c_void);

// SAFETY : les objets WASAPI sont créés dans l'appartement multithread (MTA, voir
// `ensure_com`) ; ils sont alors libres de thread et peuvent changer de thread propriétaire.
// Le lecteur n'y accède jamais depuis deux threads à la fois (`&mut self` côté sortie).
unsafe impl Send for ComPtr {}

impl ComPtr {
    /// Prend possession d'un pointeur rendu par une méthode COM réussie.
    fn from_out(raw: *mut c_void, context: &str) -> io::Result<Self> {
        if raw.is_null() {
            return Err(io::Error::other(format!("{context} : pointeur COM nul")));
        }
        Ok(Self(raw))
    }

    /// Vtable de l'interface `V` que l'on sait implémentée par cet objet.
    fn vtbl<V>(&self) -> &V {
        // SAFETY : `self.0` est un objet COM vivant (non nul, référence possédée) dont la
        // première donnée est le pointeur vers sa vtable ; l'appelant choisit `V` conforme à
        // l'IID avec lequel l'objet a été obtenu, donc la vtable a au moins ces champs.
        unsafe { &**(self.0 as *const *const V) }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        // SAFETY : la référence est possédée (obtenue d'une méthode COM, jamais dupliquée) ;
        // on la rend exactement une fois.
        unsafe {
            (self.vtbl::<IUnknownVtbl>().release)(self.0);
        }
    }
}

/// Entre dans l'appartement multithread COM pour le thread courant. Appel idempotent ;
/// on ne désinitialise jamais : le compteur COM du thread reste positif jusqu'à sa fin,
/// ce qui évite qu'un objet survive à son appartement.
pub(super) fn ensure_com() -> io::Result<()> {
    // SAFETY : paramètre réservé nul comme exigé ; aucun pointeur conservé.
    let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) };
    // RPC_E_CHANGED_MODE : le thread est déjà en STA (appelant tiers) ; COM reste utilisable.
    if hr >= 0 || hr == S_FALSE || hr == RPC_E_CHANGED_MODE {
        Ok(())
    } else {
        Err(Hresult(hr).to_io("Initialisation COM"))
    }
}

/// Copie une chaîne large terminée par 0 puis la libère (allocation `CoTaskMemAlloc`).
fn take_wide_string(wide: PWSTR) -> String {
    if wide.is_null() {
        return String::new();
    }
    // SAFETY : `wide` est une chaîne UTF-16 terminée par 0 allouée par COM ; on lit jusqu'au
    // zéro inclus puis on la libère une seule fois avec l'allocateur COM.
    unsafe {
        let mut length = 0;
        while *wide.add(length) != 0 {
            length += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(wide, length));
        CoTaskMemFree(wide as *const c_void);
        text
    }
}

// --- Énumération ---------------------------------------------------------------------------

pub(super) struct DeviceEnumerator(ComPtr);

impl DeviceEnumerator {
    pub fn new() -> io::Result<Self> {
        ensure_com()?;
        let mut raw = ptr::null_mut();
        // SAFETY : CLSID/IID constants valides ; `raw` reçoit une référence possédée.
        let hr = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, ptr::null_mut(), CLSCTX_ALL, &IID_IMM_DEVICE_ENUMERATOR, &mut raw)
        };
        check_io(hr, "Création de l'énumérateur audio")?;
        Ok(Self(ComPtr::from_out(raw, "Énumérateur audio")?))
    }

    fn vtbl(&self) -> &IMMDeviceEnumeratorVtbl {
        self.0.vtbl()
    }

    /// Sorties actives (rendu), dans l'ordre du système.
    pub fn render_devices(&self) -> io::Result<Vec<Device>> {
        let mut raw = ptr::null_mut();
        // SAFETY : objet vivant, arguments par valeur, `raw` reçoit une collection possédée.
        let hr = unsafe { (self.vtbl().enum_audio_endpoints)(self.0.0, eRender, DEVICE_STATE_ACTIVE, &mut raw) };
        check_io(hr, "Énumération des sorties audio")?;
        let collection = ComPtr::from_out(raw, "Collection de périphériques")?;
        let vtbl = collection.vtbl::<IMMDeviceCollectionVtbl>();
        let mut count = 0;
        // SAFETY : collection vivante, `count` est un u32 valide en écriture.
        check_io(unsafe { (vtbl.get_count)(collection.0, &mut count) }, "Nombre de sorties")?;
        let mut devices = Vec::with_capacity(count as usize);
        for index in 0..count {
            let mut device = ptr::null_mut();
            // SAFETY : index < count ; `device` reçoit une référence possédée.
            check_io(unsafe { (vtbl.item)(collection.0, index, &mut device) }, "Lecture d'une sortie")?;
            devices.push(Device(ComPtr::from_out(device, "Périphérique")?));
        }
        Ok(devices)
    }

    /// Sortie par défaut (rôle « console »), `None` si la machine n'en a aucune.
    pub fn default_render_device(&self) -> io::Result<Option<Device>> {
        let mut raw = ptr::null_mut();
        // SAFETY : objet vivant ; `raw` reçoit une référence possédée en cas de succès.
        let hr = unsafe { (self.vtbl().get_default_audio_endpoint)(self.0.0, eRender, eConsole, &mut raw) };
        if hr == E_NOTFOUND {
            return Ok(None);
        }
        check_io(hr, "Sortie audio par défaut")?;
        Ok(Some(Device(ComPtr::from_out(raw, "Sortie par défaut")?)))
    }

    pub fn device(&self, id: &str) -> io::Result<Device> {
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        let mut raw = ptr::null_mut();
        // SAFETY : `wide` est terminé par 0 et vit pendant l'appel ; `raw` reçoit une référence possédée.
        let hr = unsafe { (self.vtbl().get_device)(self.0.0, wide.as_ptr(), &mut raw) };
        check_io(hr, "Ouverture du périphérique demandé")?;
        Ok(Device(ComPtr::from_out(raw, "Périphérique")?))
    }
}

pub(super) struct Device(ComPtr);

impl Device {
    fn vtbl(&self) -> &IMMDeviceVtbl {
        self.0.vtbl()
    }

    pub fn id(&self) -> io::Result<String> {
        let mut wide = ptr::null_mut();
        // SAFETY : objet vivant ; la chaîne rendue est allouée par COM et libérée par take_wide_string.
        check_io(unsafe { (self.vtbl().get_id)(self.0.0, &mut wide) }, "Identifiant du périphérique")?;
        Ok(take_wide_string(wide))
    }

    pub fn friendly_name(&self) -> io::Result<String> {
        Ok(self.string_property(&PKEY_DEVICE_FRIENDLY_NAME)?.unwrap_or_default())
    }

    /// Nom de l'adaptateur derrière la sortie.
    pub fn adapter_name(&self) -> Option<String> {
        self.string_property(&PKEY_DEVICE_INTERFACE_FRIENDLY_NAME).ok().flatten().filter(|name| !name.is_empty())
    }

    /// `EndpointFormFactor` : 1 haut-parleurs, 3 casque, 9 HDMI/DisplayPort…
    pub fn form_factor(&self) -> Option<u32> {
        let value = self.property(&PKEY_AUDIO_ENDPOINT_FORM_FACTOR).ok()?;
        // SAFETY : VT_UI4 garantit un entier en tête de la valeur ; rien d'alloué.
        (value.vt == VT_UI4).then(|| unsafe { value.value.raw[0] } as u32)
    }

    fn property(&self, key: &PropertyKey) -> io::Result<PropVariant> {
        let mut raw = ptr::null_mut();
        // SAFETY : objet vivant ; `raw` reçoit un magasin de propriétés possédé.
        let hr = unsafe { (self.vtbl().open_property_store)(self.0.0, STGM_READ, &mut raw) };
        check_io(hr, "Propriétés du périphérique")?;
        let store = ComPtr::from_out(raw, "Propriétés du périphérique")?;
        let mut value = PropVariant { vt: 0, reserved: [0; 3], value: PropVariantValue { raw: [0; 2] } };
        // SAFETY : clé valide, `value` initialisé (VT_EMPTY) et assez grand.
        let hr = unsafe { (store.vtbl::<IPropertyStoreVtbl>().get_value)(store.0, key, &mut value) };
        check_io(hr, "Propriété du périphérique")?;
        Ok(value)
    }

    /// Propriété texte ; `None` si absente. Les clés lues ici sont des chaînes ou des
    /// entiers : un autre type n'alloue rien.
    fn string_property(&self, key: &PropertyKey) -> io::Result<Option<String>> {
        let value = self.property(key)?;
        if value.vt == VT_LPWSTR {
            // SAFETY : VT_LPWSTR garantit que le membre actif est une chaîne allouée par COM,
            // dont nous devenons propriétaires (libérée dans take_wide_string, comme PropVariantClear).
            return Ok(Some(take_wide_string(unsafe { value.value.wide })));
        }
        Ok(None)
    }

    pub fn activate_audio_client(&self) -> io::Result<AudioClient> {
        let mut raw = ptr::null_mut();
        // SAFETY : IID valide, paramètres d'activation nuls autorisés ; `raw` reçoit une référence possédée.
        let hr = unsafe { (self.vtbl().activate)(self.0.0, &IID_IAUDIO_CLIENT, CLSCTX_ALL, ptr::null(), &mut raw) };
        check_io(hr, "Activation du client audio")?;
        Ok(AudioClient(ComPtr::from_out(raw, "Client audio")?))
    }
}

// --- Formats -------------------------------------------------------------------------------

/// WAVEFORMATEXTENSIBLE prêt à passer à WASAPI.
#[derive(Clone, Copy)]
pub(super) struct WaveFormat(WAVEFORMATEXTENSIBLE);

impl WaveFormat {
    pub fn new(sample_rate: u32, channels: u16, container_bytes: u16, valid_bits: u16, float: bool, mask: u32) -> Self {
        let block_align = channels * container_bytes;
        Self(WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                nChannels: channels,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate * u32::from(block_align),
                nBlockAlign: block_align,
                wBitsPerSample: container_bytes * 8,
                // Octets qui suivent WAVEFORMATEX dans WAVEFORMATEXTENSIBLE.
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: valid_bits },
            dwChannelMask: mask,
            SubFormat: if float { SUBTYPE_IEEE_FLOAT } else { SUBTYPE_PCM },
        })
    }

    /// Le même format avec un autre masque de haut-parleurs (0 = positions non précisées).
    pub fn with_mask(mut self, mask: u32) -> Self {
        self.0.dwChannelMask = mask;
        self
    }

    /// Le même format en WAVEFORMATEX simple, sans extension : certains pilotes de DAC USB ne
    /// reconnaissent que lui. `None` quand l'extension est obligatoire (plus de 2 canaux, ou
    /// bits utiles différents de la taille du conteneur, comme le 24 dans 32).
    pub fn plain(&self) -> Option<Self> {
        let mut base = self.0.Format;
        // SAFETY : lecture d'un champ Copy d'une union toujours initialisée par `new`.
        let valid_bits = unsafe { self.0.Samples.wValidBitsPerSample };
        if base.nChannels > 2 || valid_bits != base.wBitsPerSample {
            return None;
        }
        let sub = self.0.SubFormat;
        let float = sub.data1 == SUBTYPE_IEEE_FLOAT.data1;
        base.wFormatTag = if float { WAVE_FORMAT_IEEE_FLOAT } else { WAVE_FORMAT_PCM };
        base.cbSize = 0;
        Some(Self(WAVEFORMATEXTENSIBLE { Format: base, ..self.0 }))
    }

    /// Description courte pour les messages : « extensible, masque 0x3 » ou « simple ».
    pub fn layout(&self) -> String {
        let base = self.0.Format;
        if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
            let mask = self.0.dwChannelMask;
            format!("extensible, masque {mask:#x}")
        } else {
            "simple".to_string()
        }
    }

    fn as_ptr(&self) -> *const WAVEFORMATEX {
        &self.0 as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX
    }
}

/// Format interne du mixeur Windows (mode partagé).
#[derive(Debug, Clone, Copy)]
pub(super) struct MixFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub float: bool,
}

// --- Client audio --------------------------------------------------------------------------

pub(super) struct AudioClient(ComPtr);

impl AudioClient {
    fn vtbl(&self) -> &IAudioClientVtbl {
        self.0.vtbl()
    }

    pub fn mix_format(&self) -> io::Result<MixFormat> {
        let mut raw: *mut WAVEFORMATEX = ptr::null_mut();
        // SAFETY : objet vivant ; la structure rendue est allouée par COM.
        check_io(unsafe { (self.vtbl().get_mix_format)(self.0.0, &mut raw) }, "Format du mixeur")?;
        if raw.is_null() {
            return Err(io::Error::other("Format du mixeur : pointeur nul"));
        }
        // SAFETY : `raw` pointe sur un WAVEFORMATEX valide (éventuellement étendu, cbSize le dit) ;
        // structures empaquetées → lectures non alignées ; libéré une fois avec CoTaskMemFree.
        unsafe {
            let base = ptr::read_unaligned(raw);
            let float = if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
                let extended = ptr::read_unaligned(raw as *const WAVEFORMATEXTENSIBLE);
                let sub = extended.SubFormat;
                sub.data1 == SUBTYPE_IEEE_FLOAT.data1 && sub.data2 == SUBTYPE_IEEE_FLOAT.data2
            } else {
                base.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
            };
            CoTaskMemFree(raw as *const c_void);
            Ok(MixFormat { sample_rate: base.nSamplesPerSec, channels: base.nChannels, bits: base.wBitsPerSample, float })
        }
    }

    /// Périodes par défaut et minimale, en unités de 100 ns.
    pub fn device_period(&self) -> io::Result<(i64, i64)> {
        let (mut default, mut minimum) = (0, 0);
        // SAFETY : objet vivant, deux i64 valides en écriture.
        check_io(unsafe { (self.vtbl().get_device_period)(self.0.0, &mut default, &mut minimum) }, "Période du périphérique")?;
        Ok((default, minimum))
    }

    /// Le périphérique accepte-t-il ce format tel quel en mode exclusif ?
    pub fn supports_exclusive(&self, format: &WaveFormat) -> bool {
        // SAFETY : format valide le temps de l'appel ; en exclusif, `closest` doit être nul.
        let hr = unsafe {
            (self.vtbl().is_format_supported)(self.0.0, AUDCLNT_SHAREMODE_EXCLUSIVE, format.as_ptr(), ptr::null_mut())
        };
        hr == 0
    }

    pub fn initialize(&self, exclusive: bool, flags: u32, buffer_hns: i64, period_hns: i64, format: &WaveFormat) -> Result<(), Hresult> {
        let mode = if exclusive { AUDCLNT_SHAREMODE_EXCLUSIVE } else { AUDCLNT_SHAREMODE_SHARED };
        // SAFETY : format valide le temps de l'appel (WASAPI le copie) ; session nulle = session par défaut.
        check(unsafe { (self.vtbl().initialize)(self.0.0, mode, flags, buffer_hns, period_hns, format.as_ptr(), ptr::null()) })
    }

    /// Capacité du tampon, en trames. Valable aussi après un échec d'alignement (taille corrigée).
    pub fn buffer_size(&self) -> io::Result<u32> {
        let mut frames = 0;
        // SAFETY : objet vivant, u32 valide en écriture.
        check_io(unsafe { (self.vtbl().get_buffer_size)(self.0.0, &mut frames) }, "Taille du tampon")?;
        Ok(frames)
    }

    /// Trames déjà déposées et pas encore lues par le matériel.
    pub fn current_padding(&self) -> io::Result<u32> {
        let mut frames = 0;
        // SAFETY : objet vivant, u32 valide en écriture.
        check_io(unsafe { (self.vtbl().get_current_padding)(self.0.0, &mut frames) }, "Remplissage du tampon")?;
        Ok(frames)
    }

    pub fn set_event(&self, event: &Event) -> io::Result<()> {
        // SAFETY : l'événement est un handle valide qui vit au moins aussi longtemps que le
        // client (la sortie possède les deux et ferme le client en premier).
        check_io(unsafe { (self.vtbl().set_event_handle)(self.0.0, event.0) }, "Événement du flux")
    }

    pub fn start(&self) -> io::Result<()> {
        // SAFETY : objet vivant initialisé.
        check_io(unsafe { (self.vtbl().start)(self.0.0) }, "Démarrage du flux")
    }

    pub fn stop(&self) -> io::Result<()> {
        // SAFETY : objet vivant initialisé.
        check_io(unsafe { (self.vtbl().stop)(self.0.0) }, "Arrêt du flux")
    }

    pub fn reset(&self) -> io::Result<()> {
        // SAFETY : objet vivant, flux arrêté (vérifié par l'appelant, sinon erreur COM rendue).
        check_io(unsafe { (self.vtbl().reset)(self.0.0) }, "Remise à zéro du flux")
    }

    fn service(&self, iid: &GUID, context: &str) -> io::Result<ComPtr> {
        let mut raw = ptr::null_mut();
        // SAFETY : objet vivant initialisé ; `raw` reçoit une référence possédée.
        check_io(unsafe { (self.vtbl().get_service)(self.0.0, iid, &mut raw) }, context)?;
        ComPtr::from_out(raw, context)
    }

    pub fn render_client(&self) -> io::Result<RenderClient> {
        Ok(RenderClient(self.service(&IID_IAUDIO_RENDER_CLIENT, "Service de rendu")?))
    }

    pub fn clock(&self) -> io::Result<AudioClock> {
        let clock = self.service(&IID_IAUDIO_CLOCK, "Horloge du flux")?;
        let mut frequency = 0;
        // SAFETY : horloge vivante, u64 valide en écriture.
        check_io(unsafe { (clock.vtbl::<IAudioClockVtbl>().get_frequency)(clock.0, &mut frequency) }, "Fréquence de l'horloge")?;
        if frequency == 0 {
            return Err(io::Error::other("Horloge du flux : fréquence nulle"));
        }
        Ok(AudioClock { clock, frequency })
    }
}

pub(super) struct RenderClient(ComPtr);

impl RenderClient {
    /// Dépose `frames` trames (`data` = exactement leurs octets) dans le tampon matériel.
    pub fn write(&self, frames: u32, data: &[u8]) -> io::Result<()> {
        let vtbl = self.0.vtbl::<IAudioRenderClientVtbl>();
        let mut buffer: *mut u8 = ptr::null_mut();
        // SAFETY : objet vivant ; l'appelant a vérifié que `frames` tient dans la place libre.
        check_io(unsafe { (vtbl.get_buffer)(self.0.0, frames, &mut buffer) }, "Accès au tampon matériel")?;
        if buffer.is_null() {
            return Err(io::Error::other("Accès au tampon matériel : pointeur nul"));
        }
        // SAFETY : GetBuffer a réservé `frames` trames, soit `data.len()` octets (vérifié par
        // l'appelant : frames × taille de trame) ; les zones ne se chevauchent pas.
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), buffer, data.len());
        }
        // SAFETY : on rend exactement le nombre de trames réservées.
        check_io(unsafe { (vtbl.release_buffer)(self.0.0, frames, 0) }, "Remise du tampon matériel")
    }
}

pub(super) struct AudioClock {
    clock: ComPtr,
    frequency: u64,
}

impl AudioClock {
    /// Secondes restituées depuis le dernier Reset, sous forme (position, fréquence).
    pub fn position(&self) -> io::Result<(u64, u64)> {
        let mut position = 0;
        // SAFETY : horloge vivante ; QPC facultatif (nul).
        let hr = unsafe { (self.clock.vtbl::<IAudioClockVtbl>().get_position)(self.clock.0, &mut position, ptr::null_mut()) };
        check_io(hr, "Position de l'horloge")?;
        Ok((position, self.frequency))
    }
}

// --- Événement et priorité -----------------------------------------------------------------

/// Événement auto-réinitialisé signalé par WASAPI quand une période se libère.
pub(super) struct Event(HANDLE);

// SAFETY : un handle d'événement noyau est utilisable depuis n'importe quel thread.
unsafe impl Send for Event {}

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY : attributs et nom nuls autorisés ; auto-reset, non signalé.
        let handle = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    /// Attend le signal ; `false` si le délai expire.
    pub fn wait(&self, timeout_ms: u32) -> io::Result<bool> {
        // SAFETY : handle valide possédé.
        match unsafe { WaitForSingleObject(self.0, timeout_ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY : handle possédé, fermé une seule fois.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Inscription du thread courant à la classe MMCSS « Pro Audio » (priorité temps réel douce).
pub(super) struct ProAudioPriority(HANDLE);

// SAFETY : le handle n'est qu'un jeton ; le rendre depuis un autre thread échoue sans danger.
unsafe impl Send for ProAudioPriority {}

impl ProAudioPriority {
    pub fn enable() -> Option<Self> {
        let name: Vec<u16> = "Pro Audio".encode_utf16().chain(std::iter::once(0)).collect();
        let mut index = 0;
        // SAFETY : nom terminé par 0 vivant pendant l'appel, index valide en écriture.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut index) };
        (!handle.is_null()).then_some(Self(handle))
    }
}

impl Drop for ProAudioPriority {
    fn drop(&mut self) {
        // SAFETY : jeton rendu par AvSetMmThreadCharacteristicsW, rendu une seule fois.
        unsafe {
            AvRevertMmThreadCharacteristics(self.0);
        }
    }
}
