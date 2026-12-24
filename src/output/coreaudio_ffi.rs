//! FFI CoreAudio : seul fichier macOS de la sortie audio qui contient du code `unsafe`.
//!
//! - AudioToolbox (AudioQueue) : file de tampons alimentée par nous, consommée par un thread
//!   interne qui nous rend chaque tampon joué par un rappel (callback).
//! - CoreAudio (AudioObject) : énumération des périphériques, fréquences, hog mode, flux et
//!   formats physiques, et IOProc branché directement sur le périphérique (chemin exclusif).
//! - CoreFoundation : chaînes CFString (noms, identifiants UID).

use super::coreaudio_plan::{
    FLAG_IS_FLOAT, FLAG_IS_PACKED, FLAG_IS_SIGNED_INTEGER, FORMAT_LINEAR_PCM, RangedFormat, StreamDescription,
};
use std::ffi::{CString, c_char, c_void};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

type OsStatus = i32;
type AudioQueueRef = *mut c_void;
type CfStringRef = *const c_void;
type AudioObjectId = u32;

/// `StreamDescription` a la disposition exacte d'`AudioStreamBasicDescription`.
type AudioStreamBasicDescription = StreamDescription;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioValueRange {
    minimum: f64,
    maximum: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioStreamRangedDescription {
    format: AudioStreamBasicDescription,
    sample_rate_range: AudioValueRange,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

/// Liste de taille variable : `number_buffers` éléments à partir de `buffers`.
#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct AudioQueueBuffer {
    capacity: u32,
    data: *mut c_void,
    byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

#[repr(C)]
struct SmpteTime {
    subframes: i16,
    subframe_divisor: i16,
    counter: u32,
    kind: u32,
    flags: u32,
    hours: i16,
    minutes: i16,
    seconds: i16,
    frames: i16,
}

#[repr(C)]
struct AudioTimeStamp {
    sample_time: f64,
    host_time: u64,
    rate_scalar: f64,
    word_clock_time: u64,
    smpte_time: SmpteTime,
    flags: u32,
    reserved: u32,
}

#[repr(C)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type OutputCallback = unsafe extern "C" fn(user: *mut c_void, queue: AudioQueueRef, buffer: *mut AudioQueueBuffer);

type DeviceIoProc = unsafe extern "C" fn(
    device: AudioObjectId,
    now: *const AudioTimeStamp,
    input: *const AudioBufferList,
    input_time: *const AudioTimeStamp,
    output: *mut AudioBufferList,
    output_time: *const AudioTimeStamp,
    client: *mut c_void,
) -> OsStatus;
/// `AudioDeviceIOProcID` : pointeur opaque rendu par le HAL.
type IoProcId = *mut c_void;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewOutput(
        format: *const AudioStreamBasicDescription,
        callback: OutputCallback,
        user: *mut c_void,
        run_loop: *const c_void,
        run_loop_mode: CfStringRef,
        flags: u32,
        queue: *mut AudioQueueRef,
    ) -> OsStatus;
    fn AudioQueueAllocateBuffer(queue: AudioQueueRef, bytes: u32, buffer: *mut *mut AudioQueueBuffer) -> OsStatus;
    fn AudioQueueEnqueueBuffer(queue: AudioQueueRef, buffer: *mut AudioQueueBuffer, packets: u32, descriptions: *const c_void) -> OsStatus;
    fn AudioQueueStart(queue: AudioQueueRef, start: *const AudioTimeStamp) -> OsStatus;
    fn AudioQueuePause(queue: AudioQueueRef) -> OsStatus;
    fn AudioQueueStop(queue: AudioQueueRef, immediate: u8) -> OsStatus;
    fn AudioQueueReset(queue: AudioQueueRef) -> OsStatus;
    fn AudioQueueFlush(queue: AudioQueueRef) -> OsStatus;
    fn AudioQueueDispose(queue: AudioQueueRef, immediate: u8) -> OsStatus;
    fn AudioQueueGetCurrentTime(queue: AudioQueueRef, timeline: *mut c_void, time: *mut AudioTimeStamp, discontinuity: *mut u8) -> OsStatus;
    fn AudioQueueSetProperty(queue: AudioQueueRef, id: u32, data: *const c_void, size: u32) -> OsStatus;
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: AudioObjectId,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> OsStatus;
    fn AudioObjectGetPropertyData(
        object: AudioObjectId,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> OsStatus;
    fn AudioObjectSetPropertyData(
        object: AudioObjectId,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> OsStatus;
    fn AudioDeviceCreateIOProcID(device: AudioObjectId, proc_: DeviceIoProc, client: *mut c_void, id: *mut IoProcId) -> OsStatus;
    fn AudioDeviceDestroyIOProcID(device: AudioObjectId, id: IoProcId) -> OsStatus;
    fn AudioDeviceStart(device: AudioObjectId, id: IoProcId) -> OsStatus;
    fn AudioDeviceStop(device: AudioObjectId, id: IoProcId) -> OsStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringGetLength(string: CfStringRef) -> isize;
    fn CFStringGetCString(string: CfStringRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFStringCreateWithCString(allocator: *const c_void, text: *const c_char, encoding: u32) -> CfStringRef;
    fn CFRelease(object: *const c_void);
}

const fn four_cc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

const SYSTEM_OBJECT: AudioObjectId = 1;
const SCOPE_GLOBAL: u32 = four_cc(b"glob");
const SCOPE_OUTPUT: u32 = four_cc(b"outp");
const ELEMENT_MAIN: u32 = 0;
const HARDWARE_DEVICES: u32 = four_cc(b"dev#");
const HARDWARE_DEFAULT_OUTPUT: u32 = four_cc(b"dOut");
const DEVICE_STREAMS: u32 = four_cc(b"stm#");
const OBJECT_NAME: u32 = four_cc(b"lnam");
const DEVICE_UID: u32 = four_cc(b"uid ");
const OBJECT_MANUFACTURER: u32 = four_cc(b"lmak");
const DEVICE_TRANSPORT_TYPE: u32 = four_cc(b"tran");
const DEVICE_NOMINAL_RATE: u32 = four_cc(b"nsrt");
/// Fréquences nominales déclarées : en scope GLOBAL (en scope Output, la liste est vide).
const DEVICE_AVAILABLE_RATES: u32 = four_cc(b"nsr#");
const DEVICE_HOG_MODE: u32 = four_cc(b"oink");
const DEVICE_BUFFER_FRAME_SIZE: u32 = four_cc(b"fsiz");
const DEVICE_BUFFER_FRAME_RANGE: u32 = four_cc(b"fsz#");
const DEVICE_STREAM_CONFIGURATION: u32 = four_cc(b"slay");
const DEVICE_IS_ALIVE: u32 = four_cc(b"livn");
const STREAM_PHYSICAL_FORMAT: u32 = four_cc(b"pft ");
/// Formats physiques avec leur plage de fréquences (`'pft#'`, l'ancien sélecteur, ne
/// renvoie que des AudioStreamBasicDescription simples).
const STREAM_AVAILABLE_PHYSICAL_FORMATS: u32 = four_cc(b"pfta");
const STREAM_VIRTUAL_FORMAT: u32 = four_cc(b"sfmt");
const QUEUE_CURRENT_DEVICE: u32 = four_cc(b"aqcd");
const CF_UTF8: u32 = 0x0800_0100;

fn status_error(context: &str, status: OsStatus) -> io::Error {
    let code = (status as u32).to_be_bytes();
    let readable = code.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ');
    let detail = if readable { format!("'{}'", String::from_utf8_lossy(&code)) } else { status.to_string() };
    io::Error::other(format!("{context} : erreur CoreAudio {detail}"))
}

fn check(context: &str, status: OsStatus) -> io::Result<()> {
    if status == 0 { Ok(()) } else { Err(status_error(context, status)) }
}

// --- Chaînes CoreFoundation ----------------------------------------------------------------

/// Copie une CFString puis la libère (règle « Copy » : nous en sommes propriétaires).
fn take_cf_string(string: CfStringRef) -> String {
    if string.is_null() {
        return String::new();
    }
    // SAFETY : `string` est une CFString valide possédée ; le tampon est assez grand pour
    // l'UTF-8 le plus long (4 octets par unité UTF-16) plus le zéro final ; libérée une fois.
    unsafe {
        let capacity = CFStringGetLength(string) * 4 + 1;
        let mut buffer = vec![0u8; capacity.max(1) as usize];
        let ok = CFStringGetCString(string, buffer.as_mut_ptr() as *mut c_char, capacity, CF_UTF8);
        CFRelease(string);
        if ok == 0 {
            return String::new();
        }
        let end = buffer.iter().position(|&byte| byte == 0).unwrap_or(buffer.len());
        String::from_utf8_lossy(&buffer[..end]).into_owned()
    }
}

/// CFString possédée, libérée à la destruction.
struct CfString(CfStringRef);

impl CfString {
    fn new(text: &str) -> io::Result<Self> {
        let c_text = CString::new(text).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Identifiant invalide"))?;
        // SAFETY : chaîne C valide ; allocateur par défaut (nul).
        let string = unsafe { CFStringCreateWithCString(ptr::null(), c_text.as_ptr(), CF_UTF8) };
        if string.is_null() {
            return Err(io::Error::other("Création d'une CFString impossible"));
        }
        Ok(Self(string))
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY : objet créé par CFStringCreateWithCString, libéré une seule fois.
        unsafe { CFRelease(self.0) };
    }
}

// --- Périphériques -------------------------------------------------------------------------

fn address(selector: u32, scope: u32) -> PropertyAddress {
    PropertyAddress { selector, scope, element: ELEMENT_MAIN }
}

fn property_size(object: AudioObjectId, selector: u32, scope: u32) -> io::Result<u32> {
    let address = address(selector, scope);
    let mut size = 0;
    // SAFETY : adresse et taille locales valides, pas de qualificatif.
    check("Taille de propriété", unsafe { AudioObjectGetPropertyDataSize(object, &address, 0, ptr::null(), &mut size) })?;
    Ok(size)
}

/// Lit une propriété de taille fixe `T` (u32, f64, CFStringRef…).
fn property<T: Copy>(object: AudioObjectId, selector: u32, scope: u32, empty: T) -> io::Result<T> {
    let address = address(selector, scope);
    let mut value = empty;
    let mut size = size_of::<T>() as u32;
    // SAFETY : `value` offre exactement `size` octets en écriture ; la propriété demandée a ce type.
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, ptr::null(), &mut size, &mut value as *mut T as *mut c_void)
    };
    check("Lecture de propriété", status)?;
    Ok(value)
}

/// Lit une propriété de taille variable en tableau de `T` (structures `#[repr(C)]`).
fn property_list<T: Copy + Default>(object: AudioObjectId, selector: u32, scope: u32) -> io::Result<Vec<T>> {
    let size = property_size(object, selector, scope)? as usize;
    let mut list = vec![T::default(); size / size_of::<T>()];
    let address = address(selector, scope);
    let mut bytes = (list.len() * size_of::<T>()) as u32;
    // SAFETY : `list` offre `bytes` octets en écriture, alignés pour `T` ; le HAL écrit des
    // éléments de ce type pour ce sélecteur et renvoie la taille réellement écrite.
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, ptr::null(), &mut bytes, list.as_mut_ptr() as *mut c_void)
    };
    check("Lecture de propriété", status)?;
    list.truncate(bytes as usize / size_of::<T>());
    Ok(list)
}

/// Écrit une propriété de taille fixe `T`.
fn set_property<T: Copy>(object: AudioObjectId, selector: u32, scope: u32, value: &T, context: &str) -> io::Result<()> {
    let address = address(selector, scope);
    // SAFETY : `value` offre exactement `size_of::<T>()` octets en lecture, du type attendu.
    let status = unsafe {
        AudioObjectSetPropertyData(object, &address, 0, ptr::null(), size_of::<T>() as u32, value as *const T as *const c_void)
    };
    check(context, status)
}

/// Périphérique CoreAudio : identifiant numérique, UID stable, nom.
pub(super) struct DeviceInfo {
    pub id: u32,
    pub uid: String,
    pub name: String,
}

pub(super) fn output_devices() -> io::Result<Vec<DeviceInfo>> {
    let size = property_size(SYSTEM_OBJECT, HARDWARE_DEVICES, SCOPE_GLOBAL)?;
    let mut ids = vec![0u32; size as usize / size_of::<u32>()];
    let address = address(HARDWARE_DEVICES, SCOPE_GLOBAL);
    let mut bytes = (ids.len() * size_of::<u32>()) as u32;
    // SAFETY : `ids` offre `bytes` octets en écriture.
    let status = unsafe {
        AudioObjectGetPropertyData(SYSTEM_OBJECT, &address, 0, ptr::null(), &mut bytes, ids.as_mut_ptr() as *mut c_void)
    };
    check("Liste des périphériques", status)?;
    ids.truncate(bytes as usize / size_of::<u32>());
    let mut list = Vec::new();
    for id in ids {
        // Un périphérique sans flux de sortie (micro) n'est pas une sortie.
        if property_size(id, DEVICE_STREAMS, SCOPE_OUTPUT).unwrap_or(0) == 0 {
            continue;
        }
        let uid = take_cf_string(property(id, DEVICE_UID, SCOPE_GLOBAL, ptr::null())?);
        let name = take_cf_string(property(id, OBJECT_NAME, SCOPE_GLOBAL, ptr::null()).unwrap_or(ptr::null()));
        list.push(DeviceInfo { id, uid, name });
    }
    Ok(list)
}

/// Fabricant déclaré par le pilote.
pub(super) fn manufacturer(device: u32) -> Option<String> {
    let name = take_cf_string(property(device, OBJECT_MANUFACTURER, SCOPE_GLOBAL, ptr::null()).ok()?);
    (!name.is_empty()).then_some(name)
}

/// Liaison (`'usb '`, `'hdmi'`, `'blue'`…).
pub(super) fn transport_type(device: u32) -> Option<u32> {
    property(device, DEVICE_TRANSPORT_TYPE, SCOPE_GLOBAL, 0u32).ok().filter(|&code| code != 0)
}

pub(super) fn default_output_device() -> io::Result<u32> {
    property(SYSTEM_OBJECT, HARDWARE_DEFAULT_OUTPUT, SCOPE_GLOBAL, 0u32)
}

pub(super) fn nominal_rate(device: u32) -> io::Result<f64> {
    property(device, DEVICE_NOMINAL_RATE, SCOPE_GLOBAL, 0f64)
}

/// Règle la fréquence du périphérique (le changement est asynchrone côté matériel).
pub(super) fn set_nominal_rate(device: u32, rate: f64) -> io::Result<()> {
    let address = address(DEVICE_NOMINAL_RATE, SCOPE_GLOBAL);
    // SAFETY : un f64 de 8 octets, conforme au type de la propriété.
    let status = unsafe {
        AudioObjectSetPropertyData(device, &address, 0, ptr::null(), size_of::<f64>() as u32, &rate as *const f64 as *const c_void)
    };
    check("Réglage de la fréquence du périphérique", status)
}

/// Fréquences nominales déclarées, en plages `(min, max)` (scope GLOBAL).
pub(super) fn available_nominal_rates(device: u32) -> io::Result<Vec<(f64, f64)>> {
    let ranges: Vec<AudioValueRange> = property_list(device, DEVICE_AVAILABLE_RATES, SCOPE_GLOBAL)?;
    Ok(ranges.iter().map(|range| (range.minimum, range.maximum)).collect())
}

/// Processus qui détient le hog mode, -1 si le périphérique est libre.
pub(super) fn hog_owner(device: u32) -> io::Result<i32> {
    property(device, DEVICE_HOG_MODE, SCOPE_GLOBAL, -1i32)
}

/// Bascule le hog mode : le HAL ignore la valeur écrite, il le donne au processus appelant
/// si le périphérique est libre, et le rend s'il le détient déjà. Renvoie le nouveau détenteur.
pub(super) fn toggle_hog_mode(device: u32) -> io::Result<i32> {
    set_property(device, DEVICE_HOG_MODE, SCOPE_GLOBAL, &(std::process::id() as i32), "Hog mode")?;
    hog_owner(device)
}

/// Flux de sortie du périphérique, dans l'ordre des tampons remis à l'IOProc.
pub(super) fn output_streams(device: u32) -> io::Result<Vec<u32>> {
    property_list(device, DEVICE_STREAMS, SCOPE_OUTPUT)
}

/// Canaux de chaque tampon de sortie (`kAudioDevicePropertyStreamConfiguration`).
pub(super) fn output_stream_channels(device: u32) -> io::Result<Vec<u32>> {
    // Tampon d'u64 : alignement suffisant pour AudioBufferList (qui contient des pointeurs).
    let size = property_size(device, DEVICE_STREAM_CONFIGURATION, SCOPE_OUTPUT)? as usize;
    if size < size_of::<AudioBufferList>() {
        return Ok(Vec::new());
    }
    let mut storage = vec![0u64; size.div_ceil(8)];
    let address = address(DEVICE_STREAM_CONFIGURATION, SCOPE_OUTPUT);
    let mut bytes = size as u32;
    // SAFETY : `storage` offre au moins `size` octets alignés sur 8 ; on ne lit ensuite que
    // les `number_buffers` éléments qui tiennent dans les octets écrits.
    unsafe {
        check(
            "Configuration des flux",
            AudioObjectGetPropertyData(device, &address, 0, ptr::null(), &mut bytes, storage.as_mut_ptr() as *mut c_void),
        )?;
        let list = storage.as_ptr() as *const AudioBufferList;
        let header = size_of::<AudioBufferList>() - size_of::<AudioBuffer>();
        let fit = (bytes as usize).saturating_sub(header) / size_of::<AudioBuffer>();
        let count = ((*list).number_buffers as usize).min(fit);
        let first = ptr::addr_of!((*list).buffers) as *const AudioBuffer;
        Ok((0..count).map(|index| (*first.add(index)).number_channels).collect())
    }
}

pub(super) fn buffer_frame_size(device: u32) -> io::Result<u32> {
    property(device, DEVICE_BUFFER_FRAME_SIZE, SCOPE_GLOBAL, 0u32)
}

/// Tailles de tampon acceptées par le pilote, en trames.
pub(super) fn buffer_frame_range(device: u32) -> io::Result<(u32, u32)> {
    let range = property(device, DEVICE_BUFFER_FRAME_RANGE, SCOPE_GLOBAL, AudioValueRange { minimum: 0.0, maximum: 0.0 })?;
    Ok((range.minimum as u32, range.maximum as u32))
}

/// Faux si le périphérique a disparu (DAC débranché) ou ne répond plus.
pub(super) fn device_is_alive(device: u32) -> bool {
    property(device, DEVICE_IS_ALIVE, SCOPE_GLOBAL, 0u32).is_ok_and(|alive| alive != 0)
}

pub(super) fn physical_format(stream: u32) -> io::Result<StreamDescription> {
    property(stream, STREAM_PHYSICAL_FORMAT, SCOPE_GLOBAL, StreamDescription::default())
}

/// Règle le format physique du flux (asynchrone côté matériel, comme la fréquence).
pub(super) fn set_physical_format(stream: u32, format: &StreamDescription) -> io::Result<()> {
    set_property(stream, STREAM_PHYSICAL_FORMAT, SCOPE_GLOBAL, format, "Réglage du format physique")
}

/// Format remis à l'IOProc (normalement Float32 entrelacé).
pub(super) fn virtual_format(stream: u32) -> io::Result<StreamDescription> {
    property(stream, STREAM_VIRTUAL_FORMAT, SCOPE_GLOBAL, StreamDescription::default())
}

pub(super) fn available_physical_formats(stream: u32) -> io::Result<Vec<RangedFormat>> {
    let list: Vec<AudioStreamRangedDescription> = property_list(stream, STREAM_AVAILABLE_PHYSICAL_FORMATS, SCOPE_GLOBAL)?;
    Ok(list
        .iter()
        .map(|ranged| RangedFormat {
            format: ranged.format,
            rate_min: ranged.sample_rate_range.minimum,
            rate_max: ranged.sample_rate_range.maximum,
        })
        .collect())
}

// --- IOProc (accès direct au périphérique) -------------------------------------------------

/// Rendu appelé par le thread temps réel du HAL : tampon Float32 entrelacé et nombre de
/// canaux du flux choisi. Ne doit ni allouer ni bloquer.
pub(super) type RenderFn = Box<dyn FnMut(&mut [f32], usize) + Send>;

struct IoContext {
    stream_index: usize,
    render: RenderFn,
}

/// Rappel du HAL : le flux choisi est rendu, les autres flux de sortie reçoivent du silence.
unsafe extern "C" fn device_io_proc(
    _device: AudioObjectId,
    _now: *const AudioTimeStamp,
    _input: *const AudioBufferList,
    _input_time: *const AudioTimeStamp,
    output: *mut AudioBufferList,
    _output_time: *const AudioTimeStamp,
    client: *mut c_void,
) -> OsStatus {
    if output.is_null() || client.is_null() {
        return 0;
    }
    // SAFETY : `client` est l'IoContext de l'IoProc, vivant jusqu'après AudioDeviceDestroyIOProcID ;
    // le HAL appelle l'IOProc depuis un seul thread à la fois. `output` est une liste valide de
    // `number_buffers` tampons dont `data` couvre `data_byte_size` octets de Float32.
    unsafe {
        let context = &mut *(client as *mut IoContext);
        let count = (*output).number_buffers as usize;
        let first = ptr::addr_of_mut!((*output).buffers) as *mut AudioBuffer;
        for index in 0..count {
            let buffer = &mut *first.add(index);
            if buffer.data.is_null() {
                continue;
            }
            let samples = buffer.data_byte_size as usize / size_of::<f32>();
            let data = std::slice::from_raw_parts_mut(buffer.data as *mut f32, samples);
            if index == context.stream_index {
                let channels = buffer.number_channels as usize;
                let render = &mut context.render;
                // Une panique ne doit pas traverser la frontière C : silence à la place.
                if catch_unwind(AssertUnwindSafe(|| render(data, channels))).is_err() {
                    data.fill(0.0);
                }
            } else {
                data.fill(0.0);
            }
        }
    }
    0
}

/// IOProc enregistré sur un périphérique ; arrêté puis détruit au `Drop`.
pub(super) struct IoProc {
    device: AudioObjectId,
    id: IoProcId,
    context: *mut IoContext,
    running: bool,
}

// SAFETY : l'IoContext n'est touché que par le thread du HAL tant que l'IOProc existe, puis
// libéré par `Drop` après sa destruction ; le rendu est `Send`.
unsafe impl Send for IoProc {}

impl IoProc {
    pub fn new(device: u32, stream_index: usize, render: RenderFn) -> io::Result<Self> {
        let context = Box::into_raw(Box::new(IoContext { stream_index, render }));
        let mut id: IoProcId = ptr::null_mut();
        // SAFETY : `context` reste valide jusqu'à la destruction de l'IOProc (Drop).
        let status = unsafe { AudioDeviceCreateIOProcID(device, device_io_proc, context as *mut c_void, &mut id) };
        if status != 0 || id.is_null() {
            // SAFETY : l'IOProc n'a pas été créé, personne d'autre ne tient `context`.
            drop(unsafe { Box::from_raw(context) });
            return Err(status_error("Création de l'IOProc", status));
        }
        Ok(Self { device, id, context, running: false })
    }

    pub fn start(&mut self) -> io::Result<()> {
        // SAFETY : IOProc valide sur ce périphérique.
        check("Démarrage du périphérique", unsafe { AudioDeviceStart(self.device, self.id) })?;
        self.running = true;
        Ok(())
    }

    /// Arrête l'IOProc ; au retour, le HAL ne l'appelle plus.
    pub fn stop(&mut self) -> io::Result<()> {
        if !self.running {
            return Ok(());
        }
        self.running = false;
        // SAFETY : IOProc valide sur ce périphérique.
        check("Arrêt du périphérique", unsafe { AudioDeviceStop(self.device, self.id) })
    }
}

impl Drop for IoProc {
    fn drop(&mut self) {
        let _ = self.stop();
        // SAFETY : IOProc arrêté puis détruit : plus aucun appel ne touche `context`, libéré une fois.
        unsafe {
            AudioDeviceDestroyIOProcID(self.device, self.id);
            drop(Box::from_raw(self.context));
        }
    }
}

// --- File de lecture -----------------------------------------------------------------------

/// Tampons libres, rendus par le rappel d'AudioQueue (thread interne) et repris par l'écrivain.
struct FreeBuffers {
    free: Mutex<Vec<usize>>,
    available: Condvar,
}

/// Rappel d'AudioQueue : le tampon a été joué, il redevient disponible.
unsafe extern "C" fn buffer_played(user: *mut c_void, _queue: AudioQueueRef, buffer: *mut AudioQueueBuffer) {
    // SAFETY : `user` pointe sur le FreeBuffers d'un Arc que la file garde vivant jusqu'après
    // AudioQueueDispose (après quoi aucun rappel n'a lieu). Pas de panique possible ici.
    let shared = unsafe { &*(user as *const FreeBuffers) };
    let mut free = shared.free.lock().unwrap_or_else(PoisonError::into_inner);
    let address = buffer as usize;
    if !free.contains(&address) {
        free.push(address);
    }
    drop(free);
    shared.available.notify_one();
}

/// Format PCM entrelacé remis à la file.
#[derive(Debug, Clone, Copy)]
pub(super) struct QueueFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bytes_per_sample: u16,
    pub float: bool,
}

pub(super) struct AudioQueue {
    queue: AudioQueueRef,
    shared: Arc<FreeBuffers>,
    buffers: Vec<usize>,
}

// SAFETY : une AudioQueue est utilisable depuis n'importe quel thread ; l'état partagé avec
// le rappel est protégé par un Mutex ; l'écrivain y accède via `&mut self`.
unsafe impl Send for AudioQueue {}

impl AudioQueue {
    pub fn new(format: QueueFormat, device_uid: Option<&str>, buffer_count: usize, buffer_bytes: u32) -> io::Result<Self> {
        let bytes_per_frame = u32::from(format.bytes_per_sample) * u32::from(format.channels);
        let description = AudioStreamBasicDescription {
            sample_rate: f64::from(format.sample_rate),
            format_id: FORMAT_LINEAR_PCM,
            format_flags: FLAG_IS_PACKED | if format.float { FLAG_IS_FLOAT } else { FLAG_IS_SIGNED_INTEGER },
            bytes_per_packet: bytes_per_frame,
            frames_per_packet: 1,
            bytes_per_frame,
            channels_per_frame: u32::from(format.channels),
            bits_per_channel: u32::from(format.bytes_per_sample) * 8,
            reserved: 0,
        };
        let shared = Arc::new(FreeBuffers { free: Mutex::new(Vec::new()), available: Condvar::new() });
        let mut queue = ptr::null_mut();
        // SAFETY : description valide ; `user` vit aussi longtemps que la file (Arc gardé dans
        // la structure, file détruite en premier) ; boucle d'exécution nulle = thread interne.
        let status = unsafe {
            AudioQueueNewOutput(
                &description,
                buffer_played,
                Arc::as_ptr(&shared) as *mut c_void,
                ptr::null(),
                ptr::null(),
                0,
                &mut queue,
            )
        };
        check("Création de la file audio", status)?;
        let mut this = Self { queue, shared, buffers: Vec::new() };
        if let Some(uid) = device_uid {
            let uid = CfString::new(uid)?;
            // SAFETY : la propriété attend une CFStringRef ; la file en garde sa propre copie.
            let status = unsafe {
                AudioQueueSetProperty(this.queue, QUEUE_CURRENT_DEVICE, &uid.0 as *const CfStringRef as *const c_void, size_of::<CfStringRef>() as u32)
            };
            check("Choix du périphérique", status)?;
        }
        for _ in 0..buffer_count {
            let mut buffer = ptr::null_mut();
            // SAFETY : file valide ; le tampon appartient à la file (libéré par Dispose).
            check("Allocation d'un tampon", unsafe { AudioQueueAllocateBuffer(this.queue, buffer_bytes, &mut buffer) })?;
            this.buffers.push(buffer as usize);
        }
        *this.shared.free.lock().unwrap_or_else(PoisonError::into_inner) = this.buffers.clone();
        Ok(this)
    }

    /// Nombre de tampons libres (non confiés à la file).
    pub fn free_count(&self) -> usize {
        self.shared.free.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Attend un tampon libre au plus `timeout` ; `false` si aucun ne s'est libéré.
    pub fn wait_free(&self, timeout: Duration) -> bool {
        let free = self.shared.free.lock().unwrap_or_else(PoisonError::into_inner);
        let (free, _) = self
            .shared
            .available
            .wait_timeout_while(free, timeout, |free| free.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        !free.is_empty()
    }

    /// Attend que tous les tampons soient rendus (fin de lecture).
    pub fn wait_all_free(&self, timeout: Duration) -> bool {
        let total = self.buffers.len();
        let free = self.shared.free.lock().unwrap_or_else(PoisonError::into_inner);
        let (free, _) = self
            .shared
            .available
            .wait_timeout_while(free, timeout, |free| free.len() < total)
            .unwrap_or_else(PoisonError::into_inner);
        free.len() >= total
    }

    /// Copie `data` dans un tampon libre et le confie à la file. Erreur si aucun n'est libre.
    pub fn enqueue(&mut self, data: &[u8]) -> io::Result<()> {
        let address = self
            .shared
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .ok_or_else(|| io::Error::other("Aucun tampon CoreAudio libre"))?;
        let buffer = address as *mut AudioQueueBuffer;
        // SAFETY : `buffer` est un tampon de cette file, rendu libre par le rappel (donc pas lu
        // en ce moment) ; on n'écrit pas au-delà de sa capacité.
        unsafe {
            let length = data.len().min((*buffer).capacity as usize);
            ptr::copy_nonoverlapping(data.as_ptr(), (*buffer).data as *mut u8, length);
            (*buffer).byte_size = length as u32;
            let status = AudioQueueEnqueueBuffer(self.queue, buffer, 0, ptr::null());
            if status != 0 {
                self.shared.free.lock().unwrap_or_else(PoisonError::into_inner).push(address);
                return Err(status_error("Envoi d'un tampon", status));
            }
        }
        Ok(())
    }

    pub fn start(&self) -> io::Result<()> {
        // SAFETY : file valide ; démarrage immédiat (horodatage nul).
        check("Démarrage de la lecture", unsafe { AudioQueueStart(self.queue, ptr::null()) })
    }

    pub fn pause(&self) -> io::Result<()> {
        // SAFETY : file valide.
        check("Pause", unsafe { AudioQueuePause(self.queue) })
    }

    /// Joue les tampons déjà confiés même s'ils n'atteignent pas le seuil de démarrage.
    pub fn flush_pending(&self) -> io::Result<()> {
        // SAFETY : file valide.
        check("Fin de lecture", unsafe { AudioQueueFlush(self.queue) })
    }

    /// Arrêt immédiat et abandon des tampons confiés ; tous redeviennent libres.
    pub fn stop_and_reset(&self) -> io::Result<()> {
        // SAFETY : file valide ; après Stop immédiat + Reset, plus aucun tampon n'est lu.
        unsafe {
            check("Arrêt", AudioQueueStop(self.queue, 1))?;
            check("Remise à zéro", AudioQueueReset(self.queue))?;
        }
        *self.shared.free.lock().unwrap_or_else(PoisonError::into_inner) = self.buffers.clone();
        Ok(())
    }

    /// Trames jouées depuis le démarrage d'après l'horloge de la file (`None` si arrêtée).
    pub fn sample_time(&self) -> Option<f64> {
        let mut time: AudioTimeStamp = AudioTimeStamp {
            sample_time: 0.0,
            host_time: 0,
            rate_scalar: 0.0,
            word_clock_time: 0,
            smpte_time: SmpteTime {
                subframes: 0,
                subframe_divisor: 0,
                counter: 0,
                kind: 0,
                flags: 0,
                hours: 0,
                minutes: 0,
                seconds: 0,
                frames: 0,
            },
            flags: 0,
            reserved: 0,
        };
        // SAFETY : file valide ; ligne temporelle facultative (nulle) ; `time` local en écriture.
        let status = unsafe { AudioQueueGetCurrentTime(self.queue, ptr::null_mut(), &mut time, ptr::null_mut()) };
        (status == 0).then_some(time.sample_time.max(0.0))
    }
}

impl Drop for AudioQueue {
    fn drop(&mut self) {
        // SAFETY : destruction immédiate ; ensuite plus aucun rappel, l'Arc peut disparaître.
        unsafe {
            AudioQueueDispose(self.queue, 1);
        }
    }
}
