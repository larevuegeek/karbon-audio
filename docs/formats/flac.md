# FLAC natif : notre premier exemple

[Index](../README.md) · [Codec FLAC](../codecs/flac.md)

Le fichier commence par `fLaC`, puis STREAMINFO, d'éventuelles autres métadonnées et les trames audio. STREAMINFO est le premier bloc ; son contenu fait toujours 34 octets. [Structure normative, RFC 9639, sections 5 et 8](https://www.rfc-editor.org/rfc/rfc9639.html).

## Nos premiers octets, positions dans le fichier

```text
Indice :  0   1   2   3 | 4 | 5  6  7 | 8  9 | 10 11
Valeur :102  76  97  67 | 0 | 0  0 34 |16  0 | 16  0
         f   L   a   C
```

| Indices inclus | Taille | Signification |
| --- | --- | --- |
| 0–3 | 4 | Signature `fLaC` |
| 4 | 1 | Drapeau dernier bloc, puis type sur 7 bits |
| 5–7 | 3 | Longueur du contenu, entier big-endian : 34 |
| 8–41 | 34 | Contenu de STREAMINFO |

L'octet **d'indice 4**, donc le **cinquième octet**, donne le type. `[0, 0, 34]` occupe les indices **5, 6, 7**, donc les sixième, septième et huitième octets. Ces trois valeurs représentent ensemble une seule longueur.

```rust
let block_type = header[4] & 0x7F;
if block_type != 0 || header[5..8] != [0, 0, 34] {
    return AudioFormatResult::Unknown;
}
```

Ici `||` signifie « ou ». Nous refusons ce début si le type n'est pas STREAMINFO **ou** si la longueur annoncée n'est pas 34. Il faut avoir vérifié `header.len() >= 8` avant ce code.

## À l'intérieur de STREAMINFO

Positions toujours relatives au **début du fichier** :

| Indices inclus | Champ |
| --- | --- |
| 8–9 | Taille minimale d'un bloc d'échantillons, 16 bits |
| 10–11 | Taille maximale d'un bloc d'échantillons, 16 bits |
| 12–14 | Taille minimale d'une trame en octets, 24 bits |
| 15–17 | Taille maximale d'une trame en octets, 24 bits |
| 18–25 | Fréquence : 20 bits ; canaux moins 1 : 3 ; profondeur moins 1 : 5 ; total d'échantillons par canal : 36 |
| 26–41 | Empreinte MD5 de l'audio décodé, 16 octets |

Les entiers sont big-endian. Dans notre exemple `[16, 0]` donne `16 × 256 = 4096` échantillons pour les tailles de blocs. Cela ne désigne pas la taille de STREAMINFO. [Définition de STREAMINFO, section 8.2](https://www.rfc-editor.org/rfc/rfc9639.html#section-8.2).

## Ce que nous savons avec 16 octets

Notre code reconnaît la signature et l'en-tête de STREAMINFO. Il manque encore les indices 16 à 41 pour finir de lire ce premier bloc. `Detected(Flac)` n'atteste donc pas que le fichier entier est valide.

Prochaine étape proposée : lire jusqu'à 42 octets, extraire les paramètres, puis parcourir les autres métadonnées. Leur en-tête conserve le même découpage type/longueur ; le drapeau permet de savoir quand commencent les trames. Les tags textuels se trouvent notamment dans un bloc VORBIS_COMMENT. [Vue d'ensemble officielle Xiph](https://www.xiph.org/flac/documentation_format_overview.html), [types de métadonnées](https://www.rfc-editor.org/rfc/rfc9639.html#section-8).
