# Codec AC-3

[Index](../README.md) · [Structure du flux AC-3](../formats/ac3.md)

AC-3, également appelé Dolby Digital, est un codage audio avec perte. E-AC-3 emploie une syntaxe différente malgré la même synchronisation initiale ; notre détecteur les distingue par `bsid` et ne leur attribue pas indistinctement le codec AC-3. [Lecture AC-3 / E-AC-3, FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/ac3_parser.c).

Notre variante `AudioCodec::Ac3` accompagne `Candidate(Ac3)` ou `Detected(Ac3)`. Son niveau de confiance est donc celui du format associé. La confirmation contrôle trois en-têtes successifs, sans vérifier le contenu audio ni les CRC. Les canaux, la fréquence et le débit ne sont pas encore exposés dans le résultat public.

Le décodage sera une étape séparée. E-AC-3, ses sous-flux et les encapsulations demandent des traitements dédiés.
