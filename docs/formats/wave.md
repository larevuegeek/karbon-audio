# RIFF/WAVE

[Index](../README.md) · [Codec PCM](../codecs/pcm.md)

WAVE organise des blocs, appelés *chunks*. Les entiers du RIFF/WAVE classique sont little-endian.

| Indices dans le fichier | Taille | Champ |
| --- | --- | --- |
| 0–3 | 4 | `RIFF` |
| 4–7 | 4 | Taille RIFF : taille du fichier moins 8 |
| 8–11 | 4 | `WAVE` |
| 12… | Variable | Chunks |

Un chunk contient un identifiant sur 4 octets, une taille sur 4, puis son contenu. Une taille impaire entraîne un octet de bourrage, exclu de la taille annoncée. Chercher les chunks par leur structure : l'audio ne commence pas toujours à l'indice 44. [Organisation RIFF officielle](https://learn.microsoft.com/en-us/windows/win32/xaudio2/resource-interchange-file-format--riff-).

## Trouver le codec

Dans le **contenu** du chunk `fmt `, positions relatives à ce contenu :

| Indices inclus | Champ |
| --- | --- |
| 0–1 | Code du format |
| 2–3 | Nombre de canaux |
| 4–7 | Fréquence en Hz |
| 8–11 | Débit moyen en octets/s |
| 12–13 | Alignement d'un bloc |
| 14–15 | Bits par échantillon |

PCM classique utilise `0x0001`, le flottant `0x0003`. Avec `0xFFFE`, lire l'extension et son GUID `SubFormat`. Un `fmt ` PCM de 16 octets n'a pas obligatoirement de champ supplémentaire `cbSize`. [WAVEFORMATEX](https://learn.microsoft.com/en-us/windows/win32/api/mmeapi/ns-mmeapi-waveformatex), [WAVEFORMATEXTENSIBLE](https://learn.microsoft.com/en-us/windows/win32/api/mmreg/ns-mmreg-waveformatextensible).

## Notre analyseur

Le détecteur vérifie `RIFF`, le type `WAVE` et une taille RIFF d'au moins 4, pour inclure ce type. Ces contrôles demandent 12 octets et tiennent dans notre lecture initiale de 16 octets. Ils ne vérifient pas encore les chunks ni leur présence réelle dans le fichier.

Le lecteur de fichier délègue maintenant au module `source/format/wave/wave_codec_detector.rs`. Il vérifie que la taille RIFF tient dans le fichier, parcourt les chunks par leur taille (bourrage compris) et cherche le premier `fmt `. Les chunks inconnus et `data` sont sautés avec `seek` : aucun échantillon ni contenu de métadonnées volumineux n'est chargé. Le parcours est plafonné à 4096 chunks. Les octets situés après la limite RIFF ne servent pas à identifier le codec.

Les tags `0x0001` (PCM entier) et `0x0003` (flottant 32/64 bits) renvoient `AudioCodec::Pcm`. Pour `0xFFFE`, le lecteur exige une extension d'au moins 22 octets, contenue dans `fmt `, et vérifie les 16 octets du GUID PCM ou flottant. Il vérifie aussi les valeurs non nulles, les bits de stockage multiples de 8, l'alignement, le débit et la limite des bits valides. `Pcm` reste une famille générale : les paramètres ne sont pas encore exposés.

Le module lit au maximum les 40 premiers octets du contenu de `fmt `. Un WAVE ordinaire avec `fmt ` en premier demande 40 octets lus au total (16 initiaux, 8 pour l'en-tête du chunk et 16 pour son contenu ; 4 octets d'identifiant sont donc relus). Le maximum du parcours est de 4096 × 8 octets d'en-têtes et 40 octets de format, en plus des 16 octets initiaux et du saut ID3 éventuel. Un codec non pris en charge, un `fmt ` absent ou le budget atteint laisse le codec `Unknown`. Une taille incohérente ou des paramètres PCM invalides produisent `InvalidData` ; une taille RIFF dépassant le fichier produit `UnexpectedEof`.

Il s'agit du codec **annoncé par `fmt `** : le lecteur ne vérifie pas les données audio, la présence de `data` après `fmt ` ni les flux compressés éventuellement transportés dans des données déclarées PCM (DTS-CD, par exemple). RF64/BW64, Wave64, les variantes big-endian et les autres codecs WAVE restent à traiter.
