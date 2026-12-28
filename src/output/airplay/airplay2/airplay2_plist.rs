//! Listes de propriétés binaires (« bplist00 »), le format des requêtes d'AirPlay 2.
//! Lecture bornée : profondeur, nombre d'objets et longueurs sont contrôlés.

/// Valeur d'une liste de propriétés ; les dates et identifiants internes ne servent pas ici.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Plist {
    Bool(bool),
    Int(u64),
    Real(f64),
    Data(Vec<u8>),
    Text(String),
    Array(Vec<Plist>),
    Dict(Vec<(String, Plist)>),
}

const MAGIC: &[u8] = b"bplist00";
const TRAILER: usize = 32;
const MAX_DEPTH: usize = 16;
/// Objets lus au plus, références répétées comprises.
const MAX_OBJECTS: usize = 20_000;

impl From<&str> for Plist {
    fn from(text: &str) -> Self {
        Self::Text(text.to_string())
    }
}

/// Dictionnaire à partir de paires.
pub(crate) fn dict<const N: usize>(pairs: [(&str, Plist); N]) -> Plist {
    Plist::Dict(pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
}

impl Plist {
    pub(crate) fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Self::Dict(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    pub(crate) fn as_int(&self) -> Option<u64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// Port réseau non nul.
    pub(crate) fn as_port(&self) -> Option<u16> {
        self.as_int().and_then(|value| u16::try_from(value).ok()).filter(|&port| port != 0)
    }

    pub(crate) fn as_real(&self) -> Option<f64> {
        match self {
            Self::Real(value) => Some(*value),
            // Un entier négatif est écrit sur 8 octets en complément à deux.
            Self::Int(value) => Some(value.cast_signed() as f64),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> &[Plist] {
        match self {
            Self::Array(values) => values,
            _ => &[],
        }
    }

    /// Noms des clés, pour le journal : les valeurs n'y vont jamais.
    pub(crate) fn keys(&self) -> String {
        match self {
            Self::Dict(pairs) => pairs.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>().join(", "),
            _ => String::new(),
        }
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut writer = Writer::default();
        writer.add(self);
        writer.finish()
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Reader::new(bytes)?.read_root()
    }
}

// ----- Écriture -----

/// Objets encodés, références sur deux octets.
#[derive(Default)]
struct Writer {
    objects: Vec<Vec<u8>>,
}

impl Writer {
    /// Ajoute l'objet et ce qu'il contient ; rend son numéro.
    fn add(&mut self, value: &Plist) -> u16 {
        let index = self.objects.len();
        self.objects.push(Vec::new());
        let encoded = match value {
            Plist::Bool(value) => vec![if *value { 0x09 } else { 0x08 }],
            Plist::Int(value) => encoded_int(*value),
            Plist::Real(value) => [&[0x23][..], &value.to_be_bytes()].concat(),
            Plist::Data(data) => [header(0x40, data.len()), data.clone()].concat(),
            Plist::Text(text) => encoded_text(text),
            Plist::Array(values) => {
                let mut out = header(0xA0, values.len());
                for value in values {
                    out.extend_from_slice(&self.add(value).to_be_bytes());
                }
                out
            }
            Plist::Dict(pairs) => {
                let mut out = header(0xD0, pairs.len());
                let keys: Vec<u16> = pairs.iter().map(|(key, _)| self.add(&Plist::from(key.as_str()))).collect();
                let values: Vec<u16> = pairs.iter().map(|(_, value)| self.add(value)).collect();
                for reference in keys.into_iter().chain(values) {
                    out.extend_from_slice(&reference.to_be_bytes());
                }
                out
            }
        };
        self.objects[index] = encoded;
        index as u16
    }

    fn finish(self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let mut offsets = Vec::with_capacity(self.objects.len() * 4);
        for object in &self.objects {
            offsets.extend_from_slice(&(out.len() as u32).to_be_bytes());
            out.extend_from_slice(object);
        }
        let table = out.len() as u64;
        out.extend_from_slice(&offsets);
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 4, 2]);
        out.extend_from_slice(&(self.objects.len() as u64).to_be_bytes());
        out.extend_from_slice(&0u64.to_be_bytes());
        out.extend_from_slice(&table.to_be_bytes());
        out
    }
}

fn header(kind: u8, length: usize) -> Vec<u8> {
    if length < 15 { vec![kind | length as u8] } else { [vec![kind | 0x0F], encoded_int(length as u64)].concat() }
}

fn encoded_int(value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    match value {
        0..=0xFF => vec![0x10, bytes[7]],
        0x100..=0xFFFF => [&[0x11], &bytes[6..]].concat(),
        0x1_0000..=0xFFFF_FFFF => [&[0x12], &bytes[4..]].concat(),
        _ => [&[0x13], &bytes[..]].concat(),
    }
}

fn encoded_text(text: &str) -> Vec<u8> {
    if text.is_ascii() {
        return [header(0x50, text.len()), text.as_bytes().to_vec()].concat();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out = header(0x60, units.len());
    out.extend(units.into_iter().flat_map(u16::to_be_bytes));
    out
}

// ----- Lecture -----

struct Reader<'a> {
    /// Objets, sans la table des positions.
    objects: &'a [u8],
    offsets: &'a [u8],
    offset_size: usize,
    reference_size: usize,
    count: usize,
    root: usize,
    budget: usize,
    /// Octets de texte et de données encore recopiables : un objet cité mille fois ne remplit pas la mémoire.
    copies: usize,
}

fn unsigned(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |value, &byte| value << 8 | u64::from(byte))
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Option<Self> {
        let body = bytes.len().checked_sub(TRAILER)?;
        if !bytes.starts_with(MAGIC) || body < MAGIC.len() {
            return None;
        }
        let trailer = &bytes[body..];
        let (offset_size, reference_size) = (usize::from(trailer[6]), usize::from(trailer[7]));
        let number = |at: usize| usize::try_from(unsigned(&trailer[at..at + 8])).ok();
        let (count, root, table) = (number(8)?, number(16)?, number(24)?);
        if !(1..=8).contains(&offset_size) || !(1..=8).contains(&reference_size) || count > body {
            return None;
        }
        let offsets = bytes.get(table..body)?.get(..count.checked_mul(offset_size)?)?;
        Some(Self { objects: &bytes[..table], offsets, offset_size, reference_size, count, root, budget: MAX_OBJECTS, copies: body * 4 + (1 << 16) })
    }

    fn read_root(mut self) -> Option<Plist> {
        self.read(self.root, 0)
    }

    fn read(&mut self, index: usize, depth: usize) -> Option<Plist> {
        self.budget = self.budget.checked_sub(1)?;
        if index >= self.count || depth > MAX_DEPTH {
            return None;
        }
        let at = usize::try_from(unsigned(&self.offsets[index * self.offset_size..][..self.offset_size])).ok()?;
        let (&marker, rest) = self.objects.get(at..)?.split_first()?;
        let low = usize::from(marker & 0x0F);
        match marker >> 4 {
            0 => match marker {
                // Une valeur nulle vaut « faux ».
                0x00 | 0x08 | 0x09 => Some(Plist::Bool(marker == 0x09)),
                _ => None,
            },
            // Sur 16 octets, seuls les 8 derniers comptent (entiers non signés).
            1 if low <= 4 => rest.get(..1 << low).map(|bytes| Plist::Int(unsigned(bytes))),
            2 if low == 2 => Some(Plist::Real(f64::from(f32::from_be_bytes(*rest.first_chunk()?)))),
            // Une date est un nombre de secondes.
            2 | 3 if low == 3 => Some(Plist::Real(f64::from_be_bytes(*rest.first_chunk()?))),
            4 => {
                let (length, rest) = length(low, rest)?;
                self.copies = self.copies.checked_sub(length)?;
                Some(Plist::Data(rest.get(..length)?.to_vec()))
            }
            // L'ASCII annoncé peut être de l'UTF-8 chez certains fabricants.
            5 => {
                let (length, rest) = length(low, rest)?;
                self.copies = self.copies.checked_sub(length)?;
                Some(Plist::Text(String::from_utf8_lossy(rest.get(..length)?).into_owned()))
            }
            6 => {
                let (length, rest) = length(low, rest)?;
                self.copies = self.copies.checked_sub(length)?;
                let units: Vec<u16> = rest.get(..length.checked_mul(2)?)?.as_chunks::<2>().0.iter().map(|unit| u16::from_be_bytes(*unit)).collect();
                Some(Plist::Text(String::from_utf16_lossy(&units)))
            }
            // Identifiant interne : sans usage ici, mais il ne doit pas faire refuser le reste.
            8 => rest.get(..low + 1).map(|bytes| Plist::Int(unsigned(bytes))),
            0xA => {
                let (length, rest) = length(low, rest)?;
                self.references(rest, length)?.into_iter().map(|index| self.read(index, depth + 1)).collect::<Option<Vec<_>>>().map(Plist::Array)
            }
            0xD => {
                let (length, rest) = length(low, rest)?;
                let mut keys = self.references(rest, length.checked_mul(2)?)?;
                let values = keys.split_off(length);
                let mut pairs = Vec::with_capacity(length);
                for (key, value) in keys.into_iter().zip(values) {
                    let Plist::Text(key) = self.read(key, depth + 1)? else { return None };
                    pairs.push((key, self.read(value, depth + 1)?));
                }
                Some(Plist::Dict(pairs))
            }
            _ => None,
        }
    }

    fn references(&self, bytes: &[u8], count: usize) -> Option<Vec<usize>> {
        let bytes = bytes.get(..count.checked_mul(self.reference_size)?)?;
        bytes.chunks(self.reference_size).map(|reference| usize::try_from(unsigned(reference)).ok()).collect()
    }
}

/// Longueur d'un objet : dans la marque, ou dans l'entier qui la suit.
fn length(low: usize, rest: &[u8]) -> Option<(usize, &[u8])> {
    if low != 0x0F {
        return Some((low, rest));
    }
    let (&marker, rest) = rest.split_first()?;
    if marker >> 4 != 1 || marker & 0x0F > 3 {
        return None;
    }
    let (bytes, rest) = rest.split_at_checked(1 << (marker & 0x0F))?;
    Some((usize::try_from(unsigned(bytes)).ok()?, rest))
}

#[cfg(test)]
#[path = "airplay2_plist_tests.rs"]
mod tests;
