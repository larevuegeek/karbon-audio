# DSD et compression DST

[Index](../README.md) · [DSF](../formats/dsf.md) · [DFF](../formats/dff.md)

DSD représente le signal avec des échantillons sur 1 bit à une fréquence élevée. Un octet transporte donc plusieurs échantillons temporels d'un canal ; ce n'est pas une amplitude PCM 8 bits. La lecture doit respecter l'ordre des bits et l'organisation des canaux. [Lecture DSF dans FFmpeg](https://ffmpeg.org/doxygen/trunk/dsfdec_8c_source.html), [décodage DSD dans FFmpeg](https://ffmpeg.org/doxygen/trunk/dsddec_8c_source.html).

## Ce que le conteneur doit nous dire

| Information | Pourquoi la conserver |
| --- | --- |
| Fréquence des échantillons DSD | Donner un sens temporel aux bits |
| Nombre et disposition des canaux | Reconstituer chaque canal |
| Ordre des bits dans un octet | Parcourir les échantillons dans le bon sens |
| Organisation des données par canal | Localiser les octets de chaque canal |
| Nombre d'échantillons utiles | Écarter le bourrage final |

DSF et DFF organisent ces informations différemment. Pour DFF, `CMPR` peut annoncer `DST ` : c'est une compression sans perte du DSD, qu'il faut décoder avant d'obtenir les bits DSD. [Spécification DSDIFF v1.5](https://www.sonicstudio.com/pdf/dsd/DSDIFF_1.5_Spec.pdf).

## Notre progression

Notre enum distingue maintenant `Dsd` et `Dst`. En DSF, le lecteur identifie DSD dans la description `fmt ` version 1, identifiant 0. En DFF, il lit `CMPR` dans les propriétés `PROP` de type `SND ` : `DSD ` annonce le flux brut, `DST ` annonce sa compression sans perte. Aucun échantillon n'est chargé pour cette identification.

Les paramètres restent à exposer et les données à valider. Aucun décodeur DSD/DST n'est implémenté à cette étape.

La sortie audio demandera ensuite un choix séparé : transport DSD compatible ou conversion adaptée. Identifier le codec ne réalise aucune de ces opérations.
