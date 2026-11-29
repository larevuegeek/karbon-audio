# Opus

[Index](../README.md) · [Conteneur Ogg](../formats/ogg.md)

Opus est un codec avec perte combinant des modes SILK, CELT et hybrides. Sa structure de paquets est distincte de celle du fichier Ogg qui peut le transporter. [Définition du codec, RFC 6716](https://www.rfc-editor.org/rfc/rfc6716.html).

## Paquet OpusHead dans Ogg

Positions relatives au **paquet**, entiers multioctets little-endian :

| Indices inclus | Champ |
| --- | --- |
| 0–7 | `OpusHead` |
| 8 | Version |
| 9 | Nombre de canaux |
| 10–11 | `pre-skip` : échantillons initiaux à retirer, à 48 kHz |
| 12–15 | Fréquence d'entrée originale, informative |
| 16–17 | Gain de sortie signé, format Q7.8 en dB |
| 18 | Famille de correspondance des canaux |
| 19… | Configuration supplémentaire selon la famille |

La fréquence d'entrée ne dicte pas la fréquence de sortie du décodeur. Les positions temporelles d'Ogg Opus se comptent à 48 kHz. Le paquet de commentaires utilise `OpusTags`. [Encapsulation Ogg Opus, RFC 7845](https://www.rfc-editor.org/rfc/rfc7845.html).

## Notre première cible

Reconstruire le paquet Ogg, vérifier `OpusHead` et ses champs, puis conserver canaux, pre-skip, gain et mapping. Lire une signature seule ne prépare pas suffisamment la lecture audio : le pre-skip et le gain influencent la restitution.

La détection des codecs Ogg est reportée : `detect_audio_codec` retourne encore `Unknown` pour ce conteneur. Pour le moment, nous reconnaissons uniquement le conteneur Ogg. L'extraction de ses paquets et l'identification d'Opus viendront dans son traitement dédié.
