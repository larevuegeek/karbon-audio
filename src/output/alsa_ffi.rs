//! FFI ALSA : seul fichier Linux de la sortie audio qui contient du code `unsafe`.
//!
//! `libasound.so.2` est chargée à l'exécution (dlopen/dlsym) plutôt que liée à la
//! compilation : le binaire démarre sur une machine sans ALSA (conteneur Docker, NAS
//! sans carte son) et annonce simplement « aucune sortie locale ».
//! La bibliothèque n'est jamais déchargée : les pointeurs de fonctions restent valides
//! pendant toute la vie du processus.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::io;
use std::ptr;
use std::sync::OnceLock;

// dlopen/dlsym sont fournis par la libc (glibc ≥ 2.34 et musl) ; `free` libère les
// chaînes que renvoie snd_device_name_get_hint.
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn free(pointer: *mut c_void);
}

const RTLD_NOW: c_int = 2;
const SND_PCM_STREAM_PLAYBACK: c_int = 0;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;
const SND_PCM_STATE_RUNNING: c_int = 3;
const SND_PCM_STATE_PAUSED: c_int = 6;
const EAGAIN: c_int = 11;
const EPIPE: c_int = 32;
const ESTRPIPE: c_int = 86;

/// Codes `snd_pcm_format_t` utilisés.
pub(super) const FORMAT_S16_LE: c_int = 2;
pub(super) const FORMAT_S24_LE: c_int = 6;
pub(super) const FORMAT_S32_LE: c_int = 10;
pub(super) const FORMAT_FLOAT_LE: c_int = 14;
pub(super) const FORMAT_S24_3LE: c_int = 32;

type Pcm = c_void;
type HwParams = c_void;
type SwParams = c_void;

/// Table des fonctions ALSA résolues une fois pour toutes.
struct AlsaApi {
    pcm_open: unsafe extern "C" fn(*mut *mut Pcm, *const c_char, c_int, c_int) -> c_int,
    pcm_close: unsafe extern "C" fn(*mut Pcm) -> c_int,
    pcm_state: unsafe extern "C" fn(*mut Pcm) -> c_int,
    hw_params_malloc: unsafe extern "C" fn(*mut *mut HwParams) -> c_int,
    hw_params_free: unsafe extern "C" fn(*mut HwParams),
    hw_params_any: unsafe extern "C" fn(*mut Pcm, *mut HwParams) -> c_int,
    hw_params_set_rate_resample: unsafe extern "C" fn(*mut Pcm, *mut HwParams, c_uint) -> c_int,
    hw_params_set_access: unsafe extern "C" fn(*mut Pcm, *mut HwParams, c_int) -> c_int,
    hw_params_set_format: unsafe extern "C" fn(*mut Pcm, *mut HwParams, c_int) -> c_int,
    hw_params_set_channels: unsafe extern "C" fn(*mut Pcm, *mut HwParams, c_uint) -> c_int,
    hw_params_set_rate: unsafe extern "C" fn(*mut Pcm, *mut HwParams, c_uint, c_int) -> c_int,
    hw_params_set_buffer_time_near: unsafe extern "C" fn(*mut Pcm, *mut HwParams, *mut c_uint, *mut c_int) -> c_int,
    hw_params_set_period_time_near: unsafe extern "C" fn(*mut Pcm, *mut HwParams, *mut c_uint, *mut c_int) -> c_int,
    hw_params: unsafe extern "C" fn(*mut Pcm, *mut HwParams) -> c_int,
    hw_params_get_period_size: unsafe extern "C" fn(*const HwParams, *mut c_ulong, *mut c_int) -> c_int,
    hw_params_get_buffer_size: unsafe extern "C" fn(*const HwParams, *mut c_ulong) -> c_int,
    hw_params_can_pause: unsafe extern "C" fn(*const HwParams) -> c_int,
    sw_params_malloc: unsafe extern "C" fn(*mut *mut SwParams) -> c_int,
    sw_params_free: unsafe extern "C" fn(*mut SwParams),
    sw_params_current: unsafe extern "C" fn(*mut Pcm, *mut SwParams) -> c_int,
    sw_params_set_start_threshold: unsafe extern "C" fn(*mut Pcm, *mut SwParams, c_ulong) -> c_int,
    sw_params: unsafe extern "C" fn(*mut Pcm, *mut SwParams) -> c_int,
    pcm_writei: unsafe extern "C" fn(*mut Pcm, *const c_void, c_ulong) -> c_long,
    pcm_recover: unsafe extern "C" fn(*mut Pcm, c_int, c_int) -> c_int,
    pcm_prepare: unsafe extern "C" fn(*mut Pcm) -> c_int,
    pcm_drain: unsafe extern "C" fn(*mut Pcm) -> c_int,
    pcm_drop: unsafe extern "C" fn(*mut Pcm) -> c_int,
    pcm_pause: unsafe extern "C" fn(*mut Pcm, c_int) -> c_int,
    pcm_delay: unsafe extern "C" fn(*mut Pcm, *mut c_long) -> c_int,
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,
    device_name_hint: unsafe extern "C" fn(c_int, *const c_char, *mut *mut *mut c_void) -> c_int,
    device_name_get_hint: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_char,
    device_name_free_hint: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
}

static ALSA: OnceLock<Result<AlsaApi, String>> = OnceLock::new();

/// Résout un symbole et le convertit en pointeur de fonction du type attendu.
///
/// # Safety
/// `F` doit être un pointeur de fonction dont la signature correspond exactement à celle
/// du symbole C nommé (déclarations recopiées de alsa/pcm.h et alsa/control.h).
unsafe fn symbol<F: Copy>(library: *mut c_void, name: &CStr) -> Result<F, String> {
    if size_of::<F>() != size_of::<*mut c_void>() {
        return Err(format!("{} : taille de pointeur inattendue", name.to_string_lossy()));
    }
    // SAFETY : bibliothèque ouverte, nom terminé par 0.
    let address = unsafe { dlsym(library, name.as_ptr()) };
    if address.is_null() {
        return Err(format!("symbole {} absent de libasound", name.to_string_lossy()));
    }
    // SAFETY : tailles égales vérifiées ; la signature est garantie par l'appelant.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&address) })
}

fn load() -> Result<AlsaApi, String> {
    let mut library = ptr::null_mut();
    for name in [c"libasound.so.2", c"libasound.so"] {
        // SAFETY : nom terminé par 0 ; la bibliothèque n'est jamais fermée.
        library = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if !library.is_null() {
            break;
        }
    }
    if library.is_null() {
        return Err("libasound.so.2 introuvable (ALSA non installé)".into());
    }
    // SAFETY : chaque type de champ reproduit le prototype C du symbole du même nom.
    unsafe {
        Ok(AlsaApi {
            pcm_open: symbol(library, c"snd_pcm_open")?,
            pcm_close: symbol(library, c"snd_pcm_close")?,
            pcm_state: symbol(library, c"snd_pcm_state")?,
            hw_params_malloc: symbol(library, c"snd_pcm_hw_params_malloc")?,
            hw_params_free: symbol(library, c"snd_pcm_hw_params_free")?,
            hw_params_any: symbol(library, c"snd_pcm_hw_params_any")?,
            hw_params_set_rate_resample: symbol(library, c"snd_pcm_hw_params_set_rate_resample")?,
            hw_params_set_access: symbol(library, c"snd_pcm_hw_params_set_access")?,
            hw_params_set_format: symbol(library, c"snd_pcm_hw_params_set_format")?,
            hw_params_set_channels: symbol(library, c"snd_pcm_hw_params_set_channels")?,
            hw_params_set_rate: symbol(library, c"snd_pcm_hw_params_set_rate")?,
            hw_params_set_buffer_time_near: symbol(library, c"snd_pcm_hw_params_set_buffer_time_near")?,
            hw_params_set_period_time_near: symbol(library, c"snd_pcm_hw_params_set_period_time_near")?,
            hw_params: symbol(library, c"snd_pcm_hw_params")?,
            hw_params_get_period_size: symbol(library, c"snd_pcm_hw_params_get_period_size")?,
            hw_params_get_buffer_size: symbol(library, c"snd_pcm_hw_params_get_buffer_size")?,
            hw_params_can_pause: symbol(library, c"snd_pcm_hw_params_can_pause")?,
            sw_params_malloc: symbol(library, c"snd_pcm_sw_params_malloc")?,
            sw_params_free: symbol(library, c"snd_pcm_sw_params_free")?,
            sw_params_current: symbol(library, c"snd_pcm_sw_params_current")?,
            sw_params_set_start_threshold: symbol(library, c"snd_pcm_sw_params_set_start_threshold")?,
            sw_params: symbol(library, c"snd_pcm_sw_params")?,
            pcm_writei: symbol(library, c"snd_pcm_writei")?,
            pcm_recover: symbol(library, c"snd_pcm_recover")?,
            pcm_prepare: symbol(library, c"snd_pcm_prepare")?,
            pcm_drain: symbol(library, c"snd_pcm_drain")?,
            pcm_drop: symbol(library, c"snd_pcm_drop")?,
            pcm_pause: symbol(library, c"snd_pcm_pause")?,
            pcm_delay: symbol(library, c"snd_pcm_delay")?,
            strerror: symbol(library, c"snd_strerror")?,
            device_name_hint: symbol(library, c"snd_device_name_hint")?,
            device_name_get_hint: symbol(library, c"snd_device_name_get_hint")?,
            device_name_free_hint: symbol(library, c"snd_device_name_free_hint")?,
        })
    }
}

fn api() -> io::Result<&'static AlsaApi> {
    ALSA.get_or_init(load)
        .as_ref()
        .map_err(|reason| io::Error::new(io::ErrorKind::NotFound, format!("Aucune sortie audio locale : {reason}")))
}

/// Vérifie qu'ALSA est utilisable sur cette machine (chargement au premier appel).
pub(super) fn check_alsa() -> io::Result<()> {
    api().map(|_| ())
}

fn alsa_error(api: &AlsaApi, context: &str, code: c_int) -> io::Error {
    // SAFETY : snd_strerror renvoie une chaîne statique terminée par 0 (jamais libérée).
    let reason = unsafe {
        let text = (api.strerror)(code);
        if text.is_null() { "erreur inconnue".into() } else { CStr::from_ptr(text).to_string_lossy().into_owned() }
    };
    let kind = match -code {
        2 | 19 => io::ErrorKind::NotFound, // ENOENT, ENODEV
        16 => io::ErrorKind::ResourceBusy, // EBUSY
        22 => io::ErrorKind::Unsupported,  // EINVAL : configuration refusée
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, format!("{context} : {reason} ({code})"))
}

fn check(api: &AlsaApi, context: &str, code: c_int) -> io::Result<()> {
    if code < 0 { Err(alsa_error(api, context, code)) } else { Ok(()) }
}

/// Entrée de `snd_device_name_hint` : nom PCM, description, sens (`None` = les deux).
pub(super) struct DeviceHint {
    pub name: String,
    pub description: String,
    pub io: Option<String>,
}

/// Périphériques PCM déclarés par la configuration ALSA.
pub(super) fn device_hints() -> io::Result<Vec<DeviceHint>> {
    let api = api()?;
    let mut hints: *mut *mut c_void = ptr::null_mut();
    // SAFETY : carte -1 = toutes, interface « pcm » terminée par 0 ; `hints` reçoit un tableau
    // terminé par NULL, libéré plus bas avec snd_device_name_free_hint.
    check(api, "Liste des périphériques", unsafe { (api.device_name_hint)(-1, c"pcm".as_ptr(), &mut hints) })?;
    let mut list = Vec::new();
    let mut index = 0;
    loop {
        // SAFETY : tableau terminé par NULL ; on s'arrête au premier NULL.
        let hint = unsafe { *hints.add(index) };
        if hint.is_null() {
            break;
        }
        let get = |field: &CStr| -> Option<String> {
            // SAFETY : chaîne allouée par malloc dans ALSA (ou NULL), copiée puis libérée une fois.
            unsafe {
                let text = (api.device_name_get_hint)(hint, field.as_ptr());
                if text.is_null() {
                    return None;
                }
                let value = CStr::from_ptr(text).to_string_lossy().into_owned();
                free(text as *mut c_void);
                Some(value)
            }
        };
        if let Some(name) = get(c"NAME") {
            list.push(DeviceHint { name, description: get(c"DESC").unwrap_or_default(), io: get(c"IOID") });
        }
        index += 1;
    }
    // SAFETY : tableau rendu par snd_device_name_hint, libéré une seule fois.
    unsafe {
        (api.device_name_free_hint)(hints);
    }
    Ok(list)
}

/// Réglages matériels obtenus.
#[derive(Debug, Clone, Copy)]
pub(super) struct HwSetup {
    pub period_frames: u32,
    pub buffer_frames: u32,
    pub can_pause: bool,
}

/// Flux PCM de lecture ouvert en mode bloquant.
pub(super) struct PcmDevice {
    api: &'static AlsaApi,
    pcm: *mut Pcm,
}

// SAFETY : un snd_pcm_t peut être utilisé depuis n'importe quel thread tant qu'un seul
// thread l'utilise à la fois, ce que garantit `&mut self` sur toutes les opérations d'écriture.
unsafe impl Send for PcmDevice {}

impl PcmDevice {
    pub fn open(name: &str) -> io::Result<Self> {
        let api = api()?;
        let c_name = CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Nom ALSA invalide"))?;
        let mut pcm = ptr::null_mut();
        // SAFETY : nom terminé par 0, mode 0 = bloquant ; `pcm` reçoit un flux possédé.
        let code = unsafe { (api.pcm_open)(&mut pcm, c_name.as_ptr(), SND_PCM_STREAM_PLAYBACK, 0) };
        check(api, &format!("Ouverture de {name}"), code)?;
        Ok(Self { api, pcm })
    }

    /// Applique format, canaux et fréquence exacts. `resample` autorise la couche plug à
    /// rééchantillonner ; sans lui, une fréquence non native est refusée.
    pub fn configure(&mut self, format: c_int, rate: u32, channels: u16, resample: bool, buffer_us: u32) -> io::Result<HwSetup> {
        let api = self.api;
        let mut hw = ptr::null_mut();
        // SAFETY : `hw` reçoit une structure allouée par ALSA, libérée en fin de fonction.
        check(api, "Paramètres matériels", unsafe { (api.hw_params_malloc)(&mut hw) })?;
        let result = (|| -> io::Result<HwSetup> {
            let mut buffer = buffer_us;
            let mut period = buffer_us / 4;
            let mut direction = 0;
            // SAFETY : flux ouvert, `hw` valide ; les pointeurs passés désignent des variables locales vivantes.
            unsafe {
                check(api, "Configuration", (api.hw_params_any)(self.pcm, hw))?;
                check(api, "Rééchantillonnage", (api.hw_params_set_rate_resample)(self.pcm, hw, c_uint::from(resample)))?;
                check(api, "Accès entrelacé", (api.hw_params_set_access)(self.pcm, hw, SND_PCM_ACCESS_RW_INTERLEAVED))?;
                check(api, "Format d'échantillon", (api.hw_params_set_format)(self.pcm, hw, format))?;
                check(api, "Nombre de canaux", (api.hw_params_set_channels)(self.pcm, hw, c_uint::from(channels)))?;
                check(api, "Fréquence", (api.hw_params_set_rate)(self.pcm, hw, rate, 0))?;
                check(api, "Taille du tampon", (api.hw_params_set_buffer_time_near)(self.pcm, hw, &mut buffer, &mut direction))?;
                check(api, "Taille de période", (api.hw_params_set_period_time_near)(self.pcm, hw, &mut period, &mut direction))?;
                check(api, "Application des paramètres", (api.hw_params)(self.pcm, hw))?;
                let (mut period_frames, mut buffer_frames): (c_ulong, c_ulong) = (0, 0);
                check(api, "Période", (api.hw_params_get_period_size)(hw, &mut period_frames, &mut direction))?;
                check(api, "Tampon", (api.hw_params_get_buffer_size)(hw, &mut buffer_frames))?;
                let can_pause = (api.hw_params_can_pause)(hw) == 1;
                Ok(HwSetup { period_frames: period_frames as u32, buffer_frames: buffer_frames as u32, can_pause })
            }
        })();
        // SAFETY : structure allouée ci-dessus, libérée une seule fois.
        unsafe { (api.hw_params_free)(hw) };
        let setup = result?;
        self.set_start_threshold(setup.buffer_frames)?;
        Ok(setup)
    }

    /// Le périphérique prend-il ce format tel quel (sans rééchantillonnage) ? Rien n'est
    /// appliqué : l'espace de configuration est seulement restreint puis abandonné.
    pub fn supports(&self, format: c_int, rate: u32, channels: u16) -> bool {
        let api = self.api;
        let mut hw = ptr::null_mut();
        // SAFETY : `hw` reçoit une structure allouée par ALSA, libérée ci-dessous.
        if unsafe { (api.hw_params_malloc)(&mut hw) } < 0 {
            return false;
        }
        // SAFETY : flux ouvert, `hw` valide ; chaque appel ne fait que restreindre `hw`.
        let accepted = unsafe {
            (api.hw_params_any)(self.pcm, hw) >= 0
                && (api.hw_params_set_rate_resample)(self.pcm, hw, 0) >= 0
                && (api.hw_params_set_access)(self.pcm, hw, SND_PCM_ACCESS_RW_INTERLEAVED) >= 0
                && (api.hw_params_set_format)(self.pcm, hw, format) >= 0
                && (api.hw_params_set_channels)(self.pcm, hw, c_uint::from(channels)) >= 0
                && (api.hw_params_set_rate)(self.pcm, hw, rate, 0) >= 0
        };
        // SAFETY : structure allouée ci-dessus, libérée une seule fois.
        unsafe { (api.hw_params_free)(hw) };
        accepted
    }

    /// Démarre la restitution quand le tampon est plein (pas de démarrage sur un filet de données).
    fn set_start_threshold(&mut self, frames: u32) -> io::Result<()> {
        let api = self.api;
        let mut sw = ptr::null_mut();
        // SAFETY : `sw` alloué par ALSA, libéré ci-dessous ; flux configuré.
        unsafe {
            check(api, "Paramètres logiciels", (api.sw_params_malloc)(&mut sw))?;
            let result = check(api, "Paramètres logiciels", (api.sw_params_current)(self.pcm, sw))
                .and_then(|()| check(api, "Seuil de démarrage", (api.sw_params_set_start_threshold)(self.pcm, sw, c_ulong::from(frames))))
                .and_then(|()| check(api, "Application des paramètres logiciels", (api.sw_params)(self.pcm, sw)));
            (api.sw_params_free)(sw);
            result
        }
    }

    /// Écrit toutes les trames de `data` (bloque au rythme du matériel) ; rattrape un sous-débit.
    pub fn write_all(&mut self, data: &[u8], frame_bytes: usize) -> io::Result<()> {
        let api = self.api;
        let mut offset = 0;
        while offset < data.len() {
            let frames = (data.len() - offset) / frame_bytes;
            if frames == 0 {
                break;
            }
            // SAFETY : `data[offset..]` contient au moins `frames` trames complètes.
            let written = unsafe { (api.pcm_writei)(self.pcm, data[offset..].as_ptr() as *const c_void, frames as c_ulong) };
            if written >= 0 {
                offset += written as usize * frame_bytes;
                continue;
            }
            let code = written as c_int;
            if code == -EAGAIN {
                continue;
            }
            if code == -EPIPE || code == -ESTRPIPE {
                // Sous-débit (le décodage n'a pas suivi) ou suspension : on repart.
                // SAFETY : flux ouvert ; silent = 1.
                check(api, "Reprise après sous-débit", unsafe { (api.pcm_recover)(self.pcm, code, 1) })?;
                continue;
            }
            return Err(alsa_error(api, "Écriture vers la carte son", code));
        }
        Ok(())
    }

    /// Trames écrites pas encore entendues.
    pub fn delay(&self) -> io::Result<u64> {
        let mut frames: c_long = 0;
        // SAFETY : flux ouvert, variable locale valide.
        let code = unsafe { (self.api.pcm_delay)(self.pcm, &mut frames) };
        if code < 0 {
            // Flux arrêté ou en sous-débit : plus rien d'audible en attente.
            return Ok(0);
        }
        Ok(frames.max(0) as u64)
    }

    pub fn is_running(&self) -> bool {
        // SAFETY : flux ouvert.
        unsafe { (self.api.pcm_state)(self.pcm) == SND_PCM_STATE_RUNNING }
    }

    pub fn is_paused(&self) -> bool {
        // SAFETY : flux ouvert.
        unsafe { (self.api.pcm_state)(self.pcm) == SND_PCM_STATE_PAUSED }
    }

    pub fn pause(&mut self, enable: bool) -> io::Result<()> {
        // SAFETY : flux ouvert ; l'appelant vérifie l'état (RUNNING ou PAUSED).
        check(self.api, "Pause", unsafe { (self.api.pcm_pause)(self.pcm, c_int::from(enable)) })
    }

    /// Joue ce qui reste puis s'arrête (bloquant).
    pub fn drain(&mut self) -> io::Result<()> {
        // SAFETY : flux ouvert.
        check(self.api, "Fin de lecture", unsafe { (self.api.pcm_drain)(self.pcm) })
    }

    /// Abandonne immédiatement les trames en attente.
    pub fn drop_pending(&mut self) -> io::Result<()> {
        // SAFETY : flux ouvert.
        check(self.api, "Vidage du tampon", unsafe { (self.api.pcm_drop)(self.pcm) })
    }

    /// Rend le flux prêt à recevoir de nouvelles trames.
    pub fn prepare(&mut self) -> io::Result<()> {
        // SAFETY : flux ouvert.
        check(self.api, "Préparation du flux", unsafe { (self.api.pcm_prepare)(self.pcm) })
    }
}

impl Drop for PcmDevice {
    fn drop(&mut self) {
        // SAFETY : flux possédé, fermé une seule fois.
        unsafe {
            (self.api.pcm_close)(self.pcm);
        }
    }
}
