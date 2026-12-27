# beta1-datachain

Chaîne de données de [La Bataille de France](https://labatailledefrance.fr), jeu vidéo open source de reconquête de la France face aux zombies, sur une carte à l'échelle 1:1. Elle transforme des données ouvertes (BD TOPO et RGE ALTI de l'IGN, carreaux de population de l'INSEE, terres de Natural Earth, prévisions ARPEGE et MFWAM de Météo-France, constantes de marée de FES2022) en fichiers prêts pour le jeu : la France découpée en **tiles** de 1 km (relief, bâtiments, routes et leurs marques, ponts, carrefours, occupation du sol, communes, population), le graphe routier national, le réseau ferré, la carte de fond, les lieux d'intérêt, les communes, la météo et les marées.

Sur le serveur du jeu, le chart Helm `game` ([beta1-helm](https://github.com/labatailledefrance/beta1-helm)) lance cette chaîne ; le [serveur de jeu](https://github.com/labatailledefrance/beta1-server) lit ses fichiers et le [client](https://github.com/labatailledefrance/beta1-client) les télécharge à la demande. Leurs formats sont définis dans [beta1-common](https://github.com/labatailledefrance/beta1-common), partagé par les trois.

## Structure

```text
.
├── src/
│   ├── bin/sources.rs     manifeste et téléchargement des sources
│   ├── bin/chaine.rs      une étape de production par sous-commande
│   ├── bin/datachain.rs   publication complète, de bout en bout
│   └── *.rs               bibliothèque : lecture des sources (GeoPackage, 7z, GRIB2, Parquet),
│                          tiles, graphe routier, carte, lieux, communes, météo, marées
├── sources/
│   ├── manifeste.csv      fichiers sources figés (URL, taille, MD5, SHA-256), comme un lockfile
│   └── lieux.csv          lieux d'intérêt écrits à la main (centrales, barrages, sites militaires…)
├── essais/, tests/        jeu d'essai de Brest (brest.sh, empreintes attendues), test du téléchargement
└── Dockerfile             image ghcr.io/labatailledefrance/beta1-datachain
```

## Utilisation

Le dépôt ne contient **aucune donnée** : `sources` télécharge celles du manifeste chez leurs producteurs (environ 720 Go pour la France entière, relief compris).

Seules les constantes de marée de **FES2022** (34 fichiers, 5,6 Go) ne se téléchargent pas : il faut un compte [AVISO+](https://www.aviso.altimetry.fr) (gratuit), puis les copier telles quelles, sans les décompresser, dans le dossier des sources. AVISO+ limite le débit de chaque connexion : `lftp` en ouvre huit et demande le mot de passe du compte.

```sh
lftp -u 'adresse@du.compte' sftp://ftp-access.aviso.altimetry.fr:2221 -e "mirror --parallel=8 --continue \
  --include-glob '*_fes2022.nc.xz' /auxiliary/tide_model/fes2022b/ocean_tide_extrapolated SOURCES/FES2022B_OCEAN_TIDE_EXTRAPOLATED; bye"
```

Le manifeste les vérifie (taille, SHA-256) à chaque publication. Sans eux, `datachain --sans-marees` publie sans marées.

### `sources`

`sources [--manifeste FICHIER] <sous-commande> [options]` ; codes de sortie : 0 tout est là et vérifié, 1 fichiers manquants ou faux, 2 erreur.

| Sous-commande | Rôle |
|---|---|
| `telecharger` | télécharge les fichiers manquants (reprise d'un téléchargement coupé), vérifie taille et empreintes ; vérifie seulement ceux fournis à la main (FES2022) |
| `verifier` | recalcule taille et empreintes des fichiers présents |
| `inventaire` | régénère le manifeste depuis le service de téléchargement de l'IGN |
| `empreintes` | inscrit au manifeste le SHA-256 des fichiers présents dont le MD5 est bon |

| Option | Rôle | Défaut |
|---|---|---|
| `--manifeste` | manifeste lu, et réécrit par `inventaire` et `empreintes` | `sources/manifeste.csv` |
| `--destination` | dossier des sources (toutes les sous-commandes sauf `inventaire`, qui n'accepte que `--zones`) | obligatoire |
| `--zones` | départements (`D029`, `D02A`, `D974`…) ou `FRANCE` (sources nationales), séparés par des virgules ; pour `inventaire`, zones à réinventorier | toutes |
| `--ressources` | `BDTOPO`, `RGEALTI`, `INSEE`, `NATURALEARTH`, `FES` | toutes |
| `--editions` | morceau du nom de l'édition (`_5M_`, `BDTOPO`…) | toutes |
| `--connexions` | téléchargements simultanés, de 1 à 4 (`telecharger`) | 2 |

### `datachain`

La publication complète, celle que lance le chart `game` : téléchargement des sources (le manifeste est compilé dans le binaire), un processus `chaine` par département, contrôle des raccords entre départements, puis graphe routier, réseau ferré, carte, index, lieux, communes, fragments (communes et habitants de chaque tile) et marées. Le résultat est écrit dans `<tiles>/<publication>/`, marqué `COMPLET` à la fin ; relancé, `datachain` reprend où il s'était arrêté et réutilise ce qui n'a pas changé depuis une publication précédente. Le binaire `chaine` doit être dans le même dossier. Codes de sortie : 0 publication complète, 1 échec.

| Option | Rôle | Défaut |
|---|---|---|
| `--sources`, `--tiles` | dossier des sources et de leurs dérivés, dossier des publications | obligatoires |
| `--publication` | nom de la publication (`[a-z0-9-]`, 64 caractères au plus) | obligatoire |
| `--zones` | départements à produire, séparés par des virgules | toute la France |
| `--processus`, `--threads` | processus `chaine` en parallèle, threads par processus | 2, 8 |
| `--sans-telechargement` | ne rien télécharger : les sources doivent déjà être là | non |
| `--sans-marees` | publier sans marées (sans les fichiers de FES2022) : la mer reste à son niveau moyen | non |
| `--garder` | publications complètes gardées en plus de la courante ; les autres sont supprimées | 1 |
| `--adopter` | rend réutilisables les départements d'une publication produite par une version antérieure, puis sort | non |

### `chaine`

`chaine [--threads N] <sous-commande>` lance une seule étape de la publication (`--threads 0`, le défaut : tous les cœurs).

| Sous-commande | Rôle |
|---|---|
| `extraire --source ARCHIVE --sortie FICHIER` | archive 7z de la BD TOPO → GeoPackage |
| `relief --source ARCHIVE… --sortie FICHIER [--boite x0,y0,x1,y1]`, `verifier-relief PAQUET…` | archives du RGE ALTI → paquet de relief (`--boite`, en km, ne garde qu'une zone) ; relecture de toutes ses dalles |
| `national --source GPKG… --sortie FICHIER` | GeoPackages d'une zone → communes et traits de côte de référence |
| `departement …` | un département → paquets de tiles (options ci-dessous) |
| `controle DOSSIER…` | relit les tiles avec les décodeurs du jeu : doublons, raccords entre départements |
| `graphe --sortie FICHIER DOSSIER…`, `cch --graphe FICHIER --sortie FICHIER` | graphe routier national ; sa structure de recherche de chemin (CCH), lue telle quelle par le serveur |
| `rails --sortie FICHIER DOSSIER…` | réseau ferré national, pour les trains : aiguillages, croisements et bouts de ligne, sans les voies de service sans issue |
| `index`, `carte`, `paquets --sortie … DOSSIER…` | index national des tiles, carte de fond (pyramide de niveaux de zoom), liste des paquets de chaque département |
| `lieux --sortie FICHIER --national FICHIER DOSSIER…` | lieux d'intérêt (tiles et `sources/lieux.csv`) ; une commune sans mairie dans la BD TOPO y a son plus grand bâtiment |
| `communes --sortie FICHIER --national FICHIER DOSSIER…` | communes du jeu : nom, voisines, mairie, centrale ou barrage, usine d'eau potable ; `--national` répétable, une référence par zone |
| `fragments --sortie FICHIER DOSSIER…` | communes de chaque tile et leurs habitants (serveur : zombies par commune) |
| `monde --source SHP --sortie FICHIER` | terres de Natural Earth → masque des terres du globe |
| `marees --fes FICHIER… --index FICHIER --sortie FICHIER` | constantes de FES2022 (`.nc` ou `.nc.xz`, ou leurs dossiers) → marées des tiles côtières de l'index : amplitude et phase de 34 ondes, plus haute et plus basse mer sur 19 ans |
| `annuaire --marees FICHIER --tile x146_y6838 [--zone 0] --de AAAA-MM-JJ [--jours N]` | pleines et basses mers d'une tile (heures UTC), à comparer à un annuaire des marées |
| `meteo --sortie DOSSIER [--connexions 8] [--heures 48]` | dernier run publié par ARPEGE et AROME (temps au sol, nuages par étage, plafond ; AROME sur la métropole ; vent en altitude d'ARPEGE) et du modèle de vagues MFWAM → `<sortie>/meteo.bin`, échéances horaires jusqu'à `--heures` (48 au plus), `--connexions` téléchargements simultanés (≈ 900 Mo par run, rien si le dernier est déjà là) ; lancée toutes les heures par le chart `game` |

Chaque sous-commande donne ses options avec `--help` (`chaine departement --help`…) : `datachain` les appelle lui-même, on ne les lance à la main que pour refaire ou déboguer une étape.

## Compilation

Prérequis : Rust par [rustup](https://rustup.rs) (la version fixée par `rust-toolchain.toml` s'installe d'elle-même) et un compilateur C (SQLite, zstd et la cryptographie TLS sont compilés depuis leurs sources).

```sh
cargo build --release                  # target/release/{sources,chaine,datachain}
cargo test
essais/brest.sh preparer essai-ci      # télécharge les sources du Finistère, prépare les entrées
essais/brest.sh verifier essai-ci      # Brest, Ouessant et la flotte, empreintes comparées à essais/
docker build -t beta1-datachain .      # images de base sur dhi.io (docker login dhi.io)
```

La CI lance le jeu d'essai de Brest à chaque PR : une modification voulue de la sortie met à jour les empreintes de `essais/` dans la même PR. Après fusion, elle publie ce jeu en release (`essai-brest-<empreinte>`, une par sortie de la chaîne), rangé comme une publication que le serveur du jeu ouvre telle quelle, pour que les autres dépôts s'essaient sur de vraies tiles, et l'image `ghcr.io/labatailledefrance/beta1-datachain`, signée (cosign) et attestée (SLSA), qui contient les trois binaires et lance `datachain`.

## Licence

Code sous AGPL-3.0-or-later ([LICENSE](LICENSE)). Les données gardent leurs licences d'origine : Licence Ouverte 2.0 (IGN, INSEE, Météo-France), domaine public (Natural Earth), licence AVISO+ (FES2022, financé par le CNES, produit par LEGOS, NOVELTIS et CLS, distribué par AVISO+ ; seules les constantes interpolées sur les tiles sont publiées). Contribuer : [CONTRIBUTING.md](https://github.com/labatailledefrance/.github/blob/main/CONTRIBUTING.md).
