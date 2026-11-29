//! Paquet de données ASF : en-tête (correction d'erreurs, longueurs, remplissage) puis une ou
//! plusieurs charges utiles, fragments d'objets média ou charges compressées regroupant de
//! petits objets entiers.

use super::asf_object::{LeCursor, invalid};
use std::io;

/// Fragment d'objet média situé dans le paquet, aux octets [`start`, `start + len`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AsfPayload {
    pub stream: u8,
    pub object_number: u32,
    /// Position du fragment dans l'objet.
    pub offset: u32,
    /// Taille de l'objet entier.
    pub object_size: u32,
    pub start: usize,
    pub len: usize,
    /// Fragment coupé par la fin du fichier.
    pub truncated: bool,
}

/// Analyse un paquet de `packet_size` octets dont `data` contient le début (tout le paquet,
/// sauf en fin de fichier tronqué) ; `payloads` (vidé d'abord) reçoit ses fragments dans
/// l'ordre. Une erreur laisse les fragments déjà valides : le reste du paquet est ignoré.
pub(crate) fn parse_packet(
    data: &[u8],
    packet_size: usize,
    payloads: &mut Vec<AsfPayload>,
) -> io::Result<()> {
    payloads.clear();
    let truncated = || invalid("Paquet ASF tronqué");
    let mut cursor = LeCursor::new(data);
    let mut flags = cursor.u8().ok_or_else(truncated)?;
    if flags & 0x80 != 0 {
        // Données de correction d'erreurs : longueur sur 4 bits si le type de longueur vaut 0.
        if flags & 0x60 == 0 {
            cursor.bytes(usize::from(flags & 0x0F)).ok_or_else(truncated)?;
        }
        flags = cursor.u8().ok_or_else(truncated)?;
    }
    let property = cursor.u8().ok_or_else(truncated)?;
    let packet_length = cursor.sized(flags >> 5, packet_size as u32).ok_or_else(truncated)?;
    cursor.sized(flags >> 1, 0).ok_or_else(truncated)?; // Séquence.
    let padding = cursor.sized(flags >> 3, 0).ok_or_else(truncated)?;
    cursor.u32().ok_or_else(truncated)?; // Instant d'envoi.
    cursor.u16().ok_or_else(truncated)?; // Durée.
    let limit = (packet_length as usize).min(packet_size);
    if packet_length == 0 || padding as usize >= limit {
        return Err(invalid("Longueurs de paquet ASF incohérentes"));
    }
    let end = limit - padding as usize;
    let (count, length_kind) = if flags & 1 != 0 {
        let payload_flags = cursor.u8().ok_or_else(truncated)?;
        (payload_flags & 0x3F, payload_flags >> 6)
    } else {
        (1, 0)
    };
    if cursor.position > end {
        return Err(truncated());
    }
    for _ in 0..count {
        let stream = cursor.u8().ok_or_else(truncated)?;
        let object_number = cursor.sized(property >> 4, 0).ok_or_else(truncated)?;
        let offset = cursor.sized(property >> 2, 0).ok_or_else(truncated)?;
        let replicated = cursor.sized(property, 0).ok_or_else(truncated)? as usize;
        let mut object_size = 0;
        let mut compressed = false;
        match replicated {
            0 => {}
            // Charge compressée : le champ « position » porte l'instant du premier objet, cet
            // octet l'écart entre objets (horodatages inutiles ici).
            1 => {
                cursor.u8().ok_or_else(truncated)?;
                compressed = true;
            }
            2..=7 => return Err(invalid("Données répliquées ASF invalides")),
            _ => {
                // Taille de l'objet, puis instant de présentation (inutile ici).
                let replicated = cursor.bytes(replicated).ok_or_else(truncated)?;
                object_size = u32::from_le_bytes(replicated[..4].try_into().unwrap());
            }
        }
        let len = if flags & 1 != 0 {
            cursor.sized(length_kind, 0).ok_or_else(truncated)? as usize
        } else {
            end.saturating_sub(cursor.position)
        };
        // Un fragment peut déborder sur le remplissage annoncé, jamais au-delà du paquet.
        let start = cursor.position;
        if start > end || len > limit - start {
            return Err(invalid("Charge utile ASF hors du paquet"));
        }
        // Fin de fichier dans le fragment : seule la partie lue est rendue, puis on s'arrête.
        let available = data.len().saturating_sub(start);
        let cut = len > available;
        let len = len.min(available);
        cursor.position += len;
        if !compressed {
            payloads.push(AsfPayload {
                stream: stream & 0x7F,
                object_number,
                offset,
                object_size,
                start,
                len,
                truncated: cut,
            });
        } else {
            // Sous-charges : un octet de longueur puis un objet entier.
            let mut position = start;
            let mut number = object_number;
            while position < start + len {
                let size = usize::from(data[position]);
                position += 1;
                if size == 0 || size > start + len - position {
                    break;
                }
                payloads.push(AsfPayload {
                    stream: stream & 0x7F,
                    object_number: number,
                    offset: 0,
                    object_size: size as u32,
                    start: position,
                    len: size,
                    truncated: false,
                });
                position += size;
                number = number.wrapping_add(1);
            }
        }
        if cut {
            break;
        }
    }
    Ok(())
}
