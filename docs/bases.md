# Les bases pour lire un fichier binaire

[Retour à l'index](README.md)

## Un octet, une position

Un octet contient **8 bits**. Lu comme un `u8` Rust, il représente un entier de 0 à 255. C'est la structure du fichier qui donne un sens à cette valeur : caractère, taille, drapeau, morceau d'un nombre…

Avec notre exemple :

```rust
let header = [102, 76, 97, 67, 0, 0, 0, 34, 16, 0, 16, 0];
```

| Expression | Position humaine | Valeur décimale |
| --- | --- | --- |
| `header[0]` | Premier octet | 102 |
| `header[4]` | Cinquième octet | 0 |
| `header[5]` | Sixième octet | 0 |
| `header[6]` | Septième octet | 0 |
| `header[7]` | Huitième octet | 34 |

`header[5..8]` prend **trois** octets : indices 5, 6, 7. Le résultat est `[0, 0, 34]`. Il faut au moins huit octets disponibles pour accéder à cette tranche.

## Plusieurs écritures d'une même valeur

| Décimal | Hexadécimal Rust | Binaire sur 8 bits |
| --- | --- | --- |
| 7 | `0x07` | `00000111` |
| 34 | `0x22` | `00100010` |
| 63 | `0x3F` | `00111111` |
| 127 | `0x7F` | `01111111` |
| 128 | `0x80` | `10000000` |
| 255 | `0xFF` | `11111111` |

Ainsi, `0x3F` ne vaut pas `00000111`. Les préfixes changent l'écriture, pas la valeur.

Les valeurs `[102, 76, 97, 67]` correspondent aux caractères ASCII `fLaC`. En Rust, `b"fLaC"` permet d'écrire directement ces octets. Attention : `[34]` contient le nombre 34 ; `b"34"` contient deux caractères, soit `[51, 52]`.

## Un nombre peut occuper plusieurs octets

Pour un entier de trois octets `a, b, c` :

```text
Big-endian    : a × 65536 + b × 256 + c
Little-endian : a + b × 256 + c × 65536
```

Big-endian signifie que l'octet de poids fort arrive en premier. `[0, 0, 34]` vaut donc 34 en big-endian, mais 2 228 224 en little-endian.

Pour deux octets, Rust propose notamment :

```rust
let big = u16::from_be_bytes([16, 0]);    // 4096
let little = u16::from_le_bytes([16, 0]); // 16
```

L'ordre est défini par le format du fichier, indépendamment de l'ordinateur qui le lit.

## Plusieurs informations dans un octet

Dans l'en-tête d'un bloc de métadonnées FLAC, l'octet d'indice 4 est partagé :

```text
bit :       7 | 6 5 4 3 2 1 0
sens : dernier | type du bloc
```

L'opérateur `&` compare chaque paire de bits : seul `1 & 1` donne 1. Le masque `0x7F` garde les sept bits de droite :

```text
valeur : 10000000  = 128
masque : 01111111  = 127
résultat 00000000  = 0
```

Ainsi, `header[4] & 0x7F` extrait le type. Avec 0 ou 128, le type extrait vaut 0. Le drapeau « dernier bloc » est différent dans ces deux cas. Voir [la structure FLAC](formats/flac.md).

## Longueur annoncée et données disponibles

Un champ de longueur est une indication sur les données qui suivent. Lire la valeur 34 ne demande pas de lire immédiatement les 34 octets concernés.

Dans notre fichier FLAC : 4 octets de signature + 4 octets d'en-tête de bloc + 34 octets de contenu = **42 octets** jusqu'à la fin de STREAMINFO. Une lecture initiale de 16 octets peut lire la longueur, mais ne contient pas tout ce bloc.

En Rust, `Vec::with_capacity(16)` réserve de la place ; son `len()` vaut initialement zéro. Seule la lecture ajoute ici les octets disponibles. Toujours vérifier les longueurs avant d'indexer.

## Trois travaux différents

1. **Reconnaître** : trouver une signature ou une structure plausible.
2. **Analyser et valider** : lire les blocs, vérifier leurs limites et identifier les flux.
3. **Décoder** : transformer les données du codec en échantillons exploitables pour la lecture.

Nous construisons ces étapes progressivement. Les 16 premiers octets sont un point de départ.
