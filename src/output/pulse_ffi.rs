//! FFI PulseAudio : seul fichier de la sortie serveur son (PulseAudio, ou PipeWire par
//! pipewire-pulse) qui contient du code `unsafe`.
//!
//! `libpulse.so.0` est chargée à l'exécution, comme libasound : sans elle, ou sans serveur
//! son, la liste ne contient que les cartes ALSA. Chaque connexion a sa propre boucle
//! d'événements (`pa_mainloop`), tournée par le thread qui l'utilise : aucun thread caché.
//! Les structures C sont recopiées de pulse/introspect.h et pulse/def.h, jusqu'au dernier
//! champ lu ; l'ordre des champs DOIT suivre ces en-têtes.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

const RTLD_NOW: c_int = 2;
const CHANNELS_MAX: usize = 32;
const CONTEXT_NOAUTOSPAWN: c_int = 1;
const CONTEXT_READY: c_int = 4;
const CONTEXT_FAILED: c_int = 5;
const CONTEXT_TERMINATED: c_int = 6;
const STREAM_READY: c_int = 2;
const STREAM_FAILED: c_int = 3;
const STREAM_TERMINATED: c_int = 4;
const OPERATION_RUNNING: c_int = 0;
const STREAM_INTERPOLATE_TIMING: c_int = 0x2;
const STREAM_AUTO_TIMING_UPDATE: c_int = 0x8;
const STREAM_DONT_MOVE: c_int = 0x200;
const STREAM_ADJUST_LATENCY: c_int = 0x2000;
const SEEK_RELATIVE: c_int = 0;
const ERROR_NO_ENTITY: c_int = 5;
/// Connexion, requête : au-delà, le serveur son est tenu pour absent.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

type Mainloop = c_void;
type MainloopApi = c_void;
type Context = c_void;
type Operation = c_void;
type Stream = c_void;
type Proplist = c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SampleSpec {
    pub format: c_int,
    pub rate: u32,
    pub channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ChannelMap {
    channels: u8,
    map: [c_int; CHANNELS_MAX],
}

#[repr(C)]
struct CVolume {
    channels: u8,
    values: [u32; CHANNELS_MAX],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct BufferAttr {
    pub maxlength: u32,
    pub tlength: u32,
    pub prebuf: u32,
    pub minreq: u32,
    pub fragsize: u32,
}

/// Début de `pa_server_info`.
#[repr(C)]
struct ServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: SampleSpec,
    default_sink_name: *const c_char,
}

/// Début de `pa_sink_info`, jusqu'à `proplist`.
#[repr(C)]
struct SinkInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    owner_module: u32,
    volume: CVolume,
    mute: c_int,
    monitor_source: u32,
    monitor_source_name: *const c_char,
    latency: u64,
    driver: *const c_char,
    flags: c_int,
    proplist: *const Proplist,
}

type ServerInfoCallback = unsafe extern "C" fn(*mut Context, *const ServerInfo, *mut c_void);
type SinkInfoCallback = unsafe extern "C" fn(*mut Context, *const SinkInfo, c_int, *mut c_void);
type SuccessCallback = Option<unsafe extern "C" fn(*mut Stream, c_int, *mut c_void)>;

struct PulseApi {
    mainloop_new: unsafe extern "C" fn() -> *mut Mainloop,
    mainloop_free: unsafe extern "C" fn(*mut Mainloop),
    mainloop_get_api: unsafe extern "C" fn(*mut Mainloop) -> *mut MainloopApi,
    mainloop_prepare: unsafe extern "C" fn(*mut Mainloop, c_int) -> c_int,
    mainloop_poll: unsafe extern "C" fn(*mut Mainloop) -> c_int,
    mainloop_dispatch: unsafe extern "C" fn(*mut Mainloop) -> c_int,
    context_new: unsafe extern "C" fn(*mut MainloopApi, *const c_char) -> *mut Context,
    context_connect: unsafe extern "C" fn(*mut Context, *const c_char, c_int, *const c_void) -> c_int,
    context_get_state: unsafe extern "C" fn(*mut Context) -> c_int,
    context_errno: unsafe extern "C" fn(*mut Context) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut Context),
    context_unref: unsafe extern "C" fn(*mut Context),
    context_get_server_info: unsafe extern "C" fn(*mut Context, ServerInfoCallback, *mut c_void) -> *mut Operation,
    context_get_sink_info_list: unsafe extern "C" fn(*mut Context, SinkInfoCallback, *mut c_void) -> *mut Operation,
    context_get_sink_info_by_name: unsafe extern "C" fn(*mut Context, *const c_char, SinkInfoCallback, *mut c_void) -> *mut Operation,
    operation_get_state: unsafe extern "C" fn(*mut Operation) -> c_int,
    operation_unref: unsafe extern "C" fn(*mut Operation),
    proplist_gets: unsafe extern "C" fn(*const Proplist, *const c_char) -> *const c_char,
    stream_new: unsafe extern "C" fn(*mut Context, *const c_char, *const SampleSpec, *const ChannelMap) -> *mut Stream,
    stream_connect_playback:
        unsafe extern "C" fn(*mut Stream, *const c_char, *const BufferAttr, c_int, *const CVolume, *mut Stream) -> c_int,
    stream_get_state: unsafe extern "C" fn(*mut Stream) -> c_int,
    stream_writable_size: unsafe extern "C" fn(*mut Stream) -> usize,
    stream_write: unsafe extern "C" fn(*mut Stream, *const c_void, usize, Option<unsafe extern "C" fn(*mut c_void)>, i64, c_int) -> c_int,
    stream_cork: unsafe extern "C" fn(*mut Stream, c_int, SuccessCallback, *mut c_void) -> *mut Operation,
    stream_flush: unsafe extern "C" fn(*mut Stream, SuccessCallback, *mut c_void) -> *mut Operation,
    stream_drain: unsafe extern "C" fn(*mut Stream, SuccessCallback, *mut c_void) -> *mut Operation,
    stream_trigger: unsafe extern "C" fn(*mut Stream, SuccessCallback, *mut c_void) -> *mut Operation,
    stream_get_latency: unsafe extern "C" fn(*mut Stream, *mut u64, *mut c_int) -> c_int,
    stream_get_buffer_attr: unsafe extern "C" fn(*mut Stream) -> *const BufferAttr,
    stream_disconnect: unsafe extern "C" fn(*mut Stream) -> c_int,
    stream_unref: unsafe extern "C" fn(*mut Stream),
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,
}

static PULSE: OnceLock<Result<PulseApi, String>> = OnceLock::new();

/// # Safety
/// `F` doit être un pointeur de fonction dont la signature correspond exactement à celle
/// du symbole C nommé.
unsafe fn symbol<F: Copy>(library: *mut c_void, name: &CStr) -> Result<F, String> {
    if size_of::<F>() != size_of::<*mut c_void>() {
        return Err(format!("{} : taille de pointeur inattendue", name.to_string_lossy()));
    }
    // SAFETY : bibliothèque ouverte, nom terminé par 0.
    let address = unsafe { dlsym(library, name.as_ptr()) };
    if address.is_null() {
        return Err(format!("symbole {} absent de libpulse", name.to_string_lossy()));
    }
    // SAFETY : tailles égales vérifiées ; la signature est garantie par l'appelant.
    Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&address) })
}

fn load() -> Result<PulseApi, String> {
    // SAFETY : nom terminé par 0 ; la bibliothèque n'est jamais fermée.
    let library = unsafe { dlopen(c"libpulse.so.0".as_ptr(), RTLD_NOW) };
    if library.is_null() {
        return Err("libpulse.so.0 introuvable".into());
    }
    // SAFETY : chaque type de champ reproduit le prototype C du symbole du même nom.
    unsafe {
        Ok(PulseApi {
            mainloop_new: symbol(library, c"pa_mainloop_new")?,
            mainloop_free: symbol(library, c"pa_mainloop_free")?,
            mainloop_get_api: symbol(library, c"pa_mainloop_get_api")?,
            mainloop_prepare: symbol(library, c"pa_mainloop_prepare")?,
            mainloop_poll: symbol(library, c"pa_mainloop_poll")?,
            mainloop_dispatch: symbol(library, c"pa_mainloop_dispatch")?,
            context_new: symbol(library, c"pa_context_new")?,
            context_connect: symbol(library, c"pa_context_connect")?,
            context_get_state: symbol(library, c"pa_context_get_state")?,
            context_errno: symbol(library, c"pa_context_errno")?,
            context_disconnect: symbol(library, c"pa_context_disconnect")?,
            context_unref: symbol(library, c"pa_context_unref")?,
            context_get_server_info: symbol(library, c"pa_context_get_server_info")?,
            context_get_sink_info_list: symbol(library, c"pa_context_get_sink_info_list")?,
            context_get_sink_info_by_name: symbol(library, c"pa_context_get_sink_info_by_name")?,
            operation_get_state: symbol(library, c"pa_operation_get_state")?,
            operation_unref: symbol(library, c"pa_operation_unref")?,
            proplist_gets: symbol(library, c"pa_proplist_gets")?,
            stream_new: symbol(library, c"pa_stream_new")?,
            stream_connect_playback: symbol(library, c"pa_stream_connect_playback")?,
            stream_get_state: symbol(library, c"pa_stream_get_state")?,
            stream_writable_size: symbol(library, c"pa_stream_writable_size")?,
            stream_write: symbol(library, c"pa_stream_write")?,
            stream_cork: symbol(library, c"pa_stream_cork")?,
            stream_flush: symbol(library, c"pa_stream_flush")?,
            stream_drain: symbol(library, c"pa_stream_drain")?,
            stream_trigger: symbol(library, c"pa_stream_trigger")?,
            stream_get_latency: symbol(library, c"pa_stream_get_latency")?,
            stream_get_buffer_attr: symbol(library, c"pa_stream_get_buffer_attr")?,
            stream_disconnect: symbol(library, c"pa_stream_disconnect")?,
            stream_unref: symbol(library, c"pa_stream_unref")?,
            strerror: symbol(library, c"pa_strerror")?,
        })
    }
}

fn api() -> io::Result<&'static PulseApi> {
    PULSE
        .get_or_init(load)
        .as_ref()
        .map_err(|reason| io::Error::new(io::ErrorKind::NotFound, format!("Serveur son inaccessible : {reason}")))
}

/// Copie une chaîne C possédée par libpulse (vide si nulle).
///
/// # Safety
/// `text` est nul ou désigne une chaîne terminée par 0, vivante pendant l'appel.
unsafe fn text(text: *const c_char) -> String {
    if text.is_null() { String::new() } else { unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned() }
}

/// Propriétés d'un sink lues pour la fiche détaillée et l'accès direct.
const SINK_KEYS: [&CStr; 16] = [
    c"device.api",
    c"device.bus",
    c"device.class",
    c"device.description",
    c"device.vendor.name",
    c"device.product.name",
    c"device.profile.name",
    c"device.form_factor",
    c"alsa.card",
    c"alsa.device",
    c"alsa.card_name",
    c"api.alsa.card",
    c"api.alsa.pcm.card",
    c"api.alsa.pcm.device",
    c"api.alsa.card.name",
    c"api.bluez5.address",
];

/// Sink du serveur son.
#[derive(Debug, Clone, Default)]
pub(super) struct Sink {
    pub name: String,
    pub description: String,
    pub spec: SampleSpec,
    pub properties: Vec<(String, String)>,
}

impl Sink {
    pub fn property(&self, key: &str) -> Option<String> {
        self.properties.iter().find(|(known, _)| known == key).map(|(_, value)| value.clone())
    }
}

/// État du serveur son : sinks dans l'ordre du serveur, et celui par défaut.
pub(super) struct SoundServer {
    pub default_sink: Option<String>,
    pub sinks: Vec<Sink>,
}

/// Connexion au serveur son, avec sa boucle d'événements.
pub(super) struct Connection {
    api: &'static PulseApi,
    mainloop: *mut Mainloop,
    context: *mut Context,
}

// SAFETY : la boucle et le contexte ne servent qu'à un thread à la fois (`&mut self`, ou
// `&self` sur une sortie qui n'est pas `Sync`) ; libpulse n'y tient aucun état par thread.
unsafe impl Send for Connection {}

impl Connection {
    pub fn open() -> io::Result<Self> {
        let api = api()?;
        let name = application_name();
        // SAFETY : allocations libpulse vérifiées ; libérées dans Drop, contexte avant boucle.
        let connection = unsafe {
            let mainloop = (api.mainloop_new)();
            if mainloop.is_null() {
                return Err(io::Error::other("Boucle PulseAudio impossible"));
            }
            let context = (api.context_new)((api.mainloop_get_api)(mainloop), name.as_ptr());
            if context.is_null() {
                (api.mainloop_free)(mainloop);
                return Err(io::Error::other("Contexte PulseAudio impossible"));
            }
            Self { api, mainloop, context }
        };
        // SAFETY : contexte vivant ; serveur par défaut (nul), sans lancer de démon.
        if unsafe { (api.context_connect)(connection.context, ptr::null(), CONTEXT_NOAUTOSPAWN, ptr::null()) } < 0 {
            return Err(connection.error("Connexion au serveur son"));
        }
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            // SAFETY : contexte vivant.
            match unsafe { (api.context_get_state)(connection.context) } {
                CONTEXT_READY => return Ok(connection),
                CONTEXT_FAILED | CONTEXT_TERMINATED => return Err(connection.error("Connexion au serveur son")),
                _ => connection.iterate(deadline)?,
            }
        }
    }

    /// Un tour de boucle : attend un événement au plus jusqu'à `deadline` (dépassée : erreur).
    fn iterate(&self, deadline: Instant) -> io::Result<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Le serveur son ne répond pas"));
        }
        self.iterate_for(left.min(Duration::from_millis(100)))
    }

    /// Un tour de boucle d'au plus `timeout` (zéro : sans attendre).
    pub fn iterate_for(&self, timeout: Duration) -> io::Result<()> {
        let micros = timeout.as_micros().min(i32::MAX as u128) as c_int;
        // SAFETY : boucle vivante, utilisée par ce seul thread ; prepare, poll, dispatch dans l'ordre.
        let failed = unsafe {
            (self.api.mainloop_prepare)(self.mainloop, micros) < 0
                || (self.api.mainloop_poll)(self.mainloop) < 0
                || (self.api.mainloop_dispatch)(self.mainloop) < 0
        };
        if failed { Err(io::Error::new(io::ErrorKind::BrokenPipe, "Boucle PulseAudio arrêtée")) } else { Ok(()) }
    }

    /// Attend la fin d'une opération, puis la libère.
    fn wait(&self, operation: *mut Operation, context: &str) -> io::Result<()> {
        if operation.is_null() {
            return Err(self.error(context));
        }
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        let result = loop {
            // SAFETY : opération vivante (référence possédée).
            if unsafe { (self.api.operation_get_state)(operation) } != OPERATION_RUNNING {
                break Ok(());
            }
            if let Err(error) = self.iterate(deadline) {
                break Err(error);
            }
        };
        // SAFETY : référence rendue par libpulse, libérée une fois.
        unsafe { (self.api.operation_unref)(operation) };
        result
    }

    fn error(&self, context: &str) -> io::Error {
        // SAFETY : contexte vivant ; pa_strerror rend une chaîne statique.
        let (code, reason) = unsafe {
            let code = (self.api.context_errno)(self.context);
            (code, text((self.api.strerror)(code)))
        };
        let kind = if code == ERROR_NO_ENTITY { io::ErrorKind::NotFound } else { io::ErrorKind::Other };
        io::Error::new(kind, format!("{context} : {reason}"))
    }

    pub fn server(&self) -> io::Result<SoundServer> {
        let mut default_sink: Option<String> = None;
        // SAFETY : rappel et donnée vivants jusqu'à la fin de l'opération, attendue ici.
        let operation = unsafe {
            (self.api.context_get_server_info)(self.context, on_server_info, &mut default_sink as *mut _ as *mut c_void)
        };
        self.wait(operation, "Serveur son")?;
        let mut sinks: Vec<Sink> = Vec::new();
        // SAFETY : idem.
        let operation =
            unsafe { (self.api.context_get_sink_info_list)(self.context, on_sink_info, &mut sinks as *mut _ as *mut c_void) };
        self.wait(operation, "Liste des sorties du serveur son")?;
        Ok(SoundServer { default_sink, sinks })
    }

    pub fn sink(&self, name: &str) -> io::Result<Option<Sink>> {
        let c_name = CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Nom de sortie invalide"))?;
        let mut sinks: Vec<Sink> = Vec::new();
        // SAFETY : nom, rappel et donnée vivants jusqu'à la fin de l'opération, attendue ici.
        let operation = unsafe {
            (self.api.context_get_sink_info_by_name)(self.context, c_name.as_ptr(), on_sink_info, &mut sinks as *mut _ as *mut c_void)
        };
        match self.wait(operation, "Sortie du serveur son") {
            Ok(()) => Ok(sinks.into_iter().next()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY : objets possédés, libérés une fois, contexte avant sa boucle.
        unsafe {
            (self.api.context_disconnect)(self.context);
            (self.api.context_unref)(self.context);
            (self.api.mainloop_free)(self.mainloop);
        }
    }
}

/// Nom de l'application dans le mélangeur du système : celui de l'exécutable.
fn application_name() -> CString {
    let name = std::env::current_exe()
        .ok()
        .and_then(|path| path.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "karbon-audio".into());
    CString::new(name).unwrap_or_else(|_| c"karbon-audio".to_owned())
}

unsafe extern "C" fn on_server_info(_: *mut Context, info: *const ServerInfo, data: *mut c_void) {
    // SAFETY : `data` est l'Option<String> passée par `server`, vivante pendant l'opération ;
    // `info` est valide pendant le rappel.
    unsafe {
        let default_sink = &mut *(data as *mut Option<String>);
        if let Some(info) = info.as_ref() {
            *default_sink = Some(text(info.default_sink_name)).filter(|name| !name.is_empty());
        }
    }
}

unsafe extern "C" fn on_sink_info(_: *mut Context, info: *const SinkInfo, end: c_int, data: *mut c_void) {
    if end != 0 {
        return;
    }
    // SAFETY : `data` est le Vec<Sink> de l'appelant, vivant pendant l'opération ; `info`
    // et sa liste de propriétés sont valides pendant le rappel.
    unsafe {
        let Some(info) = info.as_ref() else { return };
        let sinks = &mut *(data as *mut Vec<Sink>);
        let Some(api) = PULSE.get().and_then(|loaded| loaded.as_ref().ok()) else { return };
        let mut properties = Vec::new();
        if !info.proplist.is_null() {
            for key in SINK_KEYS {
                let value = (api.proplist_gets)(info.proplist, key.as_ptr());
                if !value.is_null() {
                    properties.push((key.to_string_lossy().into_owned(), text(value)));
                }
            }
        }
        sinks.push(Sink { name: text(info.name), description: text(info.description), spec: info.sample_spec, properties });
    }
}

/// Le serveur son en cours, s'il y en a un.
pub(super) fn sound_server() -> io::Result<SoundServer> {
    Connection::open()?.server()
}

/// Flux de lecture vers un sink : sa connexion, avancée par le thread qui écrit.
pub(super) struct PlaybackStream {
    connection: Connection,
    stream: *mut Stream,
    pub buffer: BufferAttr,
}

// SAFETY : voir `Connection` ; le flux appartient à la même boucle.
unsafe impl Send for PlaybackStream {}

impl PlaybackStream {
    /// `sink` nul : celui par défaut. `positions` : une position de canal par canal.
    pub fn open(sink: Option<&str>, spec: SampleSpec, positions: &[c_int], target_bytes: u32) -> io::Result<Self> {
        let connection = Connection::open()?;
        let api = connection.api;
        let mut map = ChannelMap { channels: spec.channels, map: [0; CHANNELS_MAX] };
        for (slot, &position) in map.map.iter_mut().zip(positions) {
            *slot = position;
        }
        let c_sink = sink.map(CString::new).transpose().map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Nom de sortie invalide"))?;
        // SAFETY : contexte prêt ; format et positions copiés par libpulse.
        let stream = unsafe { (api.stream_new)(connection.context, c"Playback".as_ptr(), &spec, &map) };
        if stream.is_null() {
            return Err(connection.error("Flux du serveur son"));
        }
        let mut playback = Self { connection, stream, buffer: BufferAttr { maxlength: 0, tlength: 0, prebuf: 0, minreq: 0, fragsize: 0 } };
        let attr = BufferAttr { maxlength: u32::MAX, tlength: target_bytes, prebuf: u32::MAX, minreq: u32::MAX, fragsize: u32::MAX };
        let mut flags = STREAM_INTERPOLATE_TIMING | STREAM_AUTO_TIMING_UPDATE | STREAM_ADJUST_LATENCY;
        if sink.is_some() {
            // Sink choisi et débranché : perte signalée, pas de bascule silencieuse.
            flags |= STREAM_DONT_MOVE;
        }
        let device = c_sink.as_ref().map_or(ptr::null(), |name| name.as_ptr());
        // SAFETY : flux neuf ; nom et attributs vivants pendant l'appel (copiés).
        if unsafe { (api.stream_connect_playback)(stream, device, &attr, flags, ptr::null(), ptr::null_mut()) } < 0 {
            return Err(playback.connection.error("Ouverture de la sortie du serveur son"));
        }
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            match playback.state() {
                STREAM_READY => break,
                STREAM_FAILED | STREAM_TERMINATED => return Err(playback.connection.error("Ouverture de la sortie du serveur son")),
                _ => playback.connection.iterate(deadline)?,
            }
        }
        // SAFETY : flux prêt ; la structure rendue reste valide jusqu'au prochain tour de boucle.
        let buffer = unsafe { (api.stream_get_buffer_attr)(stream) };
        if let Some(buffer) = unsafe { buffer.as_ref() } {
            playback.buffer = *buffer;
        }
        Ok(playback)
    }

    fn state(&self) -> c_int {
        // SAFETY : flux vivant.
        unsafe { (self.connection.api.stream_get_state)(self.stream) }
    }

    fn check_alive(&self) -> io::Result<()> {
        match self.state() {
            STREAM_FAILED | STREAM_TERMINATED => Err(io::Error::new(io::ErrorKind::BrokenPipe, "Sortie du serveur son perdue")),
            _ => Ok(()),
        }
    }

    /// Écrit tout `data` (trames entières), en attendant la place au rythme du serveur.
    /// En pause, rien ne se libère : erreur après `ANSWER_TIMEOUT`.
    pub fn write_all(&mut self, data: &[u8], frame_bytes: usize) -> io::Result<()> {
        let api = self.connection.api;
        let mut offset = 0;
        let mut stalled_since: Option<Instant> = None;
        while offset < data.len() {
            self.connection.iterate_for(Duration::ZERO)?;
            self.check_alive()?;
            // SAFETY : flux vivant.
            let writable = unsafe { (api.stream_writable_size)(self.stream) };
            if writable == usize::MAX {
                return Err(self.connection.error("Écriture vers le serveur son"));
            }
            let bytes = writable.min(data.len() - offset) / frame_bytes * frame_bytes;
            if bytes == 0 {
                let since = *stalled_since.get_or_insert_with(Instant::now);
                if since.elapsed() > ANSWER_TIMEOUT {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "Le serveur son ne prend plus de son"));
                }
                self.connection.iterate_for(Duration::from_millis(20))?;
                continue;
            }
            stalled_since = None;
            // SAFETY : `data[offset..offset + bytes]` est lisible ; libpulse copie (pas de rappel de libération).
            let code = unsafe { (api.stream_write)(self.stream, data[offset..].as_ptr() as *const c_void, bytes, None, 0, SEEK_RELATIVE) };
            if code < 0 {
                return Err(self.connection.error("Écriture vers le serveur son"));
            }
            offset += bytes;
        }
        Ok(())
    }

    /// Joue ce qui reste, même sous le seuil de démarrage, puis rend la main.
    pub fn drain(&mut self, timeout: Duration) -> io::Result<()> {
        let api = self.connection.api;
        // SAFETY : flux vivant ; sans rappel, l'opération est attendue ici.
        let trigger = unsafe { (api.stream_trigger)(self.stream, None, ptr::null_mut()) };
        self.connection.wait(trigger, "Démarrage du flux")?;
        // SAFETY : idem.
        let operation = unsafe { (api.stream_drain)(self.stream, None, ptr::null_mut()) };
        if operation.is_null() {
            return Err(self.connection.error("Fin de lecture"));
        }
        let deadline = Instant::now() + timeout;
        let result = loop {
            // SAFETY : opération vivante.
            if unsafe { (api.operation_get_state)(operation) } != OPERATION_RUNNING {
                break Ok(());
            }
            if let Err(error) = self.check_alive().and_then(|()| self.connection.iterate(deadline)) {
                break Err(error);
            }
        };
        // SAFETY : référence possédée, libérée une fois.
        unsafe { (api.operation_unref)(operation) };
        result
    }

    pub fn cork(&mut self, paused: bool) -> io::Result<()> {
        // SAFETY : flux vivant ; opération attendue ici.
        let operation = unsafe { (self.connection.api.stream_cork)(self.stream, c_int::from(paused), None, ptr::null_mut()) };
        self.connection.wait(operation, "Pause du flux")
    }

    pub fn flush(&mut self) -> io::Result<()> {
        // SAFETY : flux vivant ; opération attendue ici.
        let operation = unsafe { (self.connection.api.stream_flush)(self.stream, None, ptr::null_mut()) };
        self.connection.wait(operation, "Vidage du flux")
    }

    /// Latence du flux (tampon client et serveur, sink compris) ; `None` avant la première
    /// mesure du serveur.
    pub fn latency(&self) -> Option<Duration> {
        let _ = self.connection.iterate_for(Duration::ZERO);
        let (mut micros, mut negative) = (0u64, 0 as c_int);
        // SAFETY : flux vivant ; variables locales valides.
        let code = unsafe { (self.connection.api.stream_get_latency)(self.stream, &mut micros, &mut negative) };
        (code >= 0).then(|| if negative != 0 { Duration::ZERO } else { Duration::from_micros(micros) })
    }
}

impl Drop for PlaybackStream {
    fn drop(&mut self) {
        // SAFETY : flux possédé, détaché puis libéré une fois, avant sa connexion.
        unsafe {
            (self.connection.api.stream_disconnect)(self.stream);
            (self.connection.api.stream_unref)(self.stream);
        }
    }
}
