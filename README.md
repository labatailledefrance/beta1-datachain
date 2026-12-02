# beta1-datachain

Chaîne de données de la beta 1 de **La Bataille de France** : elle transforme les données ouvertes de l'IGN (BD TOPO, RGE ALTI 1 m) et de l'INSEE (carreaux de population) en **tiles** de 1 km, produites et publiées par le Job `datachain`, servies par le serveur de données (nginx, image `donnees`) et téléchargées par le client à la demande.

Code porté des prototypes P-07 et P-26 ; lancé par le chart `game` (Job `datachain-<hash>`, CronJob `meteo`) depuis sa version 0.2.0.

| Étape | État |
|---|---|
| Manifeste des sources et téléchargement | fait |
| Chaîne (un processus par département), jeu d'essai de Brest en CI | fait |
| Graphe routier national (ordre CCH) | fait |
| Structure CCH (`cch.bin`, relue par mmap au serveur) | fait |
| Index national des tiles (`index.bin`) | fait |
| Pyramide de la carte (`carte/`) | fait |
| Liste des paquets (`paquets.bin`), masque du monde (`monde.bin`) | fait |
| Lieux d'intérêt de la carte (`lieux.bin`) : mairies, ports, gares, aérodromes, hôpitaux, usines d'eau potable, dépôts d'hydrocarbures des tiles ; FOB, CTM, CNPE, barrages, raffineries, bases et dépôts militaires, usines d'armement, poches de survivants écrits à la main, recalés sur la BD TOPO | fait |
| Communes du jeu (`communes.bin`) : voisines, mairie, région électrique (Voronoï des CNPE et barrages), zone d'eau potable | fait |
| Publication adressée par ses entrées (hash du digest de l'image, qui contient le manifeste des sources, et des zones), binaire `datachain`, image signée | fait |
| Job du chart `game` (PVC `sources` et `tiles`, [H-06](https://github.com/labatailledefrance/documentation/blob/main/OPEN-PROBLEMS.md#h-06--diffusion-des-tiles)) | fait (chart 0.2.0) |
| CronJob `meteo` (`chaine meteo`, même image) | fait |

Format des tiles (en-tête, sections, relief, codes) et géographie : [beta1-common](https://github.com/labatailledefrance/beta1-common) `tile`, partagé avec le serveur et le client ; la chaîne n'y ajoute que la compression zstd. `chaine controle` relit chaque tile avec les décodeurs du jeu.

## Sources

Le dépôt ne contient **aucune donnée** : chacun les retélécharge chez l'IGN et l'INSEE. [`sources/manifeste.csv`](sources/manifeste.csv) fige la liste des fichiers, comme un lockfile : URL, taille, MD5 publié par l'IGN, SHA-256 calculé par le projet. Un fichier n'est rendu visible sous son nom définitif qu'après contrôle de sa taille et de ses empreintes ; un téléchargement coupé reprend où il s'était arrêté (plage HTTP). URL en HTTPS, sur les seuls hôtes `data.geopf.fr`, `static.data.gouv.fr` et `www.insee.fr`.

```sh
cargo build --release
# Sources de Brest (BD TOPO et RGE ALTI du Finistère) et carreaux de l'INSEE
target/release/sources telecharger --destination data/sources --zones D029,FRANCE
# Recalculer les empreintes des fichiers présents
target/release/sources verifier --destination data/sources --zones D029,FRANCE
```

Filtres : `--zones` (départements `D029`, `D02A`, `D974`…, ou `FRANCE`), `--ressources` (`BDTOPO`, `RGEALTI`, `INSEE`), `--editions` (morceau du nom de l'édition, par exemple `_5M_`). Codes de sortie : 0 tout est là et vérifié, 1 fichiers manquants ou faux, 2 erreur.

Mise à jour du manifeste (nouvelle édition de la BD TOPO…), relue en PR comme une mise à jour de dépendance :

```sh
target/release/sources inventaire              # flux Atom de la Géoplateforme, métadonnées seulement
target/release/sources empreintes --destination data/sources   # SHA-256 des fichiers présents dont le MD5 est bon
```

France entière : 414 fichiers, 718 Go (BD TOPO, RGE ALTI 1 m et 5 m, INSEE). Pas de LiDAR HD ([B-01](https://github.com/labatailledefrance/documentation/blob/main/OPEN-PROBLEMS.md#b-01--chaîne-de-traitement-des-données-ign)).

## Chaîne

Portée de P-26 : mêmes octets que le prototype (Finistère entier : 18 323 tiles, empreinte identique ; 220 s et 9,7 Go de mémoire sur 16 threads).

```sh
target/release/chaine extraire --source …/BDTOPO_…_D029_….7z --sortie D029.gpkg
target/release/chaine relief --source …/RGEALTI_2-0_1M_ASC_…_D029_….7z --sortie relief/z0_1m_D029.rel
target/release/chaine national --source D029.gpkg … --sortie national-z0.bin     # communes et côtes de la zone
target/release/chaine departement --gpkg D029.gpkg --dept 29 --zone 0 \
  --national national-z0.bin --relief relief --insee200 carreaux-200m.parquet --sortie tiles-D029
target/release/chaine controle tiles-D029                                         # décodage, doublons, raccords
target/release/chaine graphe --sortie graphe.bin tiles-D029 …                     # graphe routier, ordre CCH
target/release/chaine cch --graphe graphe.bin --sortie cch.bin                    # structure CCH (mmap au serveur)
target/release/chaine index --sortie index.bin tiles-D029 …                       # index national (en-têtes)
target/release/chaine carte --sortie carte tiles-D029 …                           # carte de fond (pyramide)
target/release/chaine paquets --sortie paquets.bin D029 …                         # paquets de chaque département (client)
target/release/chaine monde --source ne_10m_land.shp --sortie monde.bin           # masque des terres (globe du client)
target/release/chaine lieux --sortie lieux.bin D029 …                             # lieux d'intérêt de la carte (client)
target/release/chaine communes --sortie communes.bin --national national-z0.bin D029 …  # communes du jeu (serveur, client)
target/release/chaine meteo --sortie /meteo                                       # prévisions ARPEGE → meteo.bin (CronJob)
```

### Météo réelle

`chaine meteo` (A-11) prend le dernier run du modèle global **ARPEGE** au quart de degré de Météo-France (paquet de surface `SP1`, quatre runs par jour, Licence Ouverte 2.0), publié **sans jeton** sur le stockage objet `meteofrance-pnt`. Elle lit l'en-tête de chaque message GRIB2 par plages HTTP, ne télécharge que les paramètres utiles (vent à 10 m, rafales, température et humidité à 2 m, nébulosité, précipitations et neige ; environ 280 Mo pour 48 h), les décode (compression CCSDS du gabarit 5.42, décodeur écrit ici, `src/aec.rs`) et garde une grille par territoire (métropole et Corse, Antilles, Guyane, La Réunion, Mayotte, Saint-Pierre-et-Miquelon) : `meteo.bin` (format `meteo` de [beta1-common](https://github.com/labatailledefrance/beta1-common), 49 échéances horaires). Pluie et neige sont des cumuls depuis le run, différenciés en mm/h. Rien n'est écrit si le fichier porte déjà le dernier run ; l'écriture est atomique (renommage). Le CronJob `meteo` du chart `game` la lance toutes les heures ; `--heures 2` sert aux essais.

### Graphe routier national

`chaine graphe` lit les routes carrossables et les ponts de toutes les tiles des départements donnés, recoud les tronçons coupés aux bords des tiles et des départements, associe les ponts (charge limite par heuristique, [B-03](https://github.com/labatailledefrance/documentation/blob/main/OPEN-PROBLEMS.md#b-03--charge-limite-des-ponts)), puis calcule l'ordre CCH (dissection imbriquée par flot inertiel, crate `cch`, [A-07](https://github.com/labatailledefrance/documentation/blob/main/OPEN-PROBLEMS.md#a-07--recherche-de-chemin)). Sortie : `graphe.bin`, au format de [beta1-common](https://github.com/labatailledefrance/beta1-common) `graph`, relu avant d'être écrit. Finistère : 246 661 nœuds, 294 574 arêtes, 15,3 Mo, 8 s ; mêmes octets que P-26, à 1 comme à 16 threads.

`chaine cch` construit la **structure CCH** de ce graphe une fois pour toutes, au lieu de chaque démarrage du serveur (France : 20 s et environ 2,5 Go de pic). Format `CCH_STRC` version 1 de la crate `cch` (celui de RoutingKit), non compressé : le serveur l'ouvre par `mmap` pour les requêtes (`CchBundle::open`) et la charge le temps de personnaliser ses classes d'itinéraire (`Cch::load_struct`). Entrée : les arcs `2e` (u → v) et `2e + 1` (v → u) rangés par nœud de départ dans l'ordre de leurs numéros (`RoadGraph::csr` de beta1-common, partagé avec le serveur : l'arc d'entrée `p` est la position `p`), ordre de contraction du graphe. Le fichier est relu par `mmap` avant d'être publié et comparé à la structure construite. Finistère et Manche : 400 000 nœuds, 1,2 M d'arcs CCH, 35,6 Mo en 1,3 s ; mêmes octets à 1 comme à tous les threads.

### Index national

`chaine index` lit l'en-tête de chaque tile des départements donnés (26 octets à son décalage dans le paquet, rien de décompressé) et écrit `index.bin`, au format de [beta1-common](https://github.com/labatailledefrance/beta1-common) `index` : drapeaux, part de bâti et habitants de chaque tile, relu avant d'être écrit. Le serveur y trouve la population de départ des tiles inertes, le client la France vue de loin, sans lire un seul paquet. Finistère : 18 323 tiles, 20 ko, 0,1 s ; France sur srv, à froid : 790 759 tiles, 64,9 M d'habitants, 414 s à un thread (plus de deux fois plus lent à deux : les têtes de lecture cherchent), fichier de 1,2 Mo ; `datachain` le lance donc à un thread. Les paquets rangent les tiles par ix **dans leur zone** : la zone est celle de l'en-tête.

### Carte de fond

`chaine carte` produit la pyramide de la carte (portée de P-26 `cartographier`, format de [beta1-common](https://github.com/labatailledefrance/beta1-common) `carte`) : tuiles de 250 × 250 pixels, onze niveaux de 1 km (4 m par pixel) à 1 024 km ; classe (mer, estran, champ, pré, bois, eau, bâti, routes), commune et 51 × 51 altitudes. Le niveau 0 se fait par bloc de 16 × 16 tiles (un paquet de tiles par département qui touche le bloc, lu d'un trait), chaque niveau au-dessus réduit les quatre paquets du niveau inférieur relus sur disque. Sortie : `carte/n<niveau>/<bx>_<by>.p07`, `carte/VERSION`, `carte/EMPREINTE`. Même empreinte à 1 et 16 threads. Finistère : 57 Mo, 18 s ; France sur srv : 4,4 Go (niveau 0 : 2,9 Go), 15 min à 16 threads.

`chaine paquets` liste les paquets `bloc_x…_y….p07` de chaque département (dossiers nommés `Dxxx`) et écrit `paquets.bin` (format `paquets` de [beta1-common](https://github.com/labatailledefrance/beta1-common)) : le client, qui lit les tiles par plages HTTP, y trouve dans quels départements chercher le paquet d'une tile. `chaine monde` rastérise les terres de Natural Earth 10 m v5.1.2 (domaine public, shapefile pris sur le dépôt GitHub à son étiquette de version, SHA-256 au manifeste) en 8 192 × 4 096 pixels, centre de pixel dans le polygone, règle pair-impair (format `monde`) : le globe du client, 0,12 Mo, 0,8 s. Tous deux sont recalculés à chaque publication (quelques secondes).

Le relief vient du RGE ALTI 1 m seul, le 5 m en secours ([B-01](https://github.com/labatailledefrance/documentation/blob/main/OPEN-PROBLEMS.md#b-01--chaîne-de-traitement-des-données-ign)).

### Jeu d'essai de Brest

[`essais/brest.sh`](essais/brest.sh) produit 25 tiles autour de Brest depuis les vraies sources du Finistère et compare leur empreinte à [`essais/brest.empreinte`](essais/brest.empreinte), puis celle de leur graphe routier à [`essais/brest-graphe.empreinte`](essais/brest-graphe.empreinte) et de sa structure CCH à [`essais/brest-cch.empreinte`](essais/brest-cch.empreinte). La CI le lance à chaque PR ; les entrées préparées (3,2 Go) sont en cache, l'IGN n'est sollicité qu'au changement d'édition. Une modification voulue de la sortie met à jour l'empreinte dans la même PR.

```sh
essais/brest.sh preparer /tmp/essai   # ~5 Go téléchargés, 3 min
essais/brest.sh verifier /tmp/essai   # 12 s, 2,8 Go de mémoire
```

### Lieux et communes

`chaine lieux` écrit `lieux.bin` (format `lieux` de [beta1-common](https://github.com/labatailledefrance/beta1-common)) : les lieux des tiles tirés des données (mairies, ports, gares, aérodromes, hôpitaux, usines d'eau potable, dépôts d'hydrocarbures), et la liste écrite à la main [`sources/lieux.csv`](sources/lieux.csv) (FOB, CTM, CNPE, barrages, raffineries, bases et dépôts militaires, usines d'armement, poches de survivants ; coordonnées à vérifier). Un point d'une catégorie qui a son type dans les tiles (CNPE, barrages, militaire) est recalé sur l'emprise de la BD TOPO de ce type la plus proche (2, 3 et 5 km ; les quartiers sont donnés par le centre de leur commune) ; plusieurs points recalés sur une même emprise n'en font qu'un, aux noms joints. Le journal nomme les points non recalés situés dans les départements lus : sur la France entière, chacun est une ligne à corriger. Finistère et Manche : 1 256 lieux (723 mairies, 196 ports, 111 militaires, 67 hôpitaux, 58 usines d'eau…), tous les points des deux départements recalés (Flamanville, base navale de Brest, Île Longue, Cherbourg, Guipavas, BA 928).

`chaine communes` écrit `communes.bin` (format `communes` de beta1-common) depuis les références nationales et les lieux : pour chaque commune, ses **voisines** (polygones qui partagent au moins deux sommets : la BD TOPO est topologiquement propre), sa **mairie** (zone « Mairie » des tiles, rattachée à la commune de sa case), sa **région électrique** (la CNPE ou le barrage le plus proche de la mairie, sinon du centre de la commune) et son **usine d'eau potable** (même règle), en métropole seulement (l'outre-mer a l'électricité et l'eau d'office). Finistère et Manche : 854 communes (avec les voisines limitrophes), 722 mairies, 2 250 paires de voisines ; sans voisine : Batz, Sein, Molène, Ouessant.

## Publication complète : `datachain`

Ce que lance le Job du chart `game` ([H-06](https://github.com/labatailledefrance/documentation/blob/main/OPEN-PROBLEMS.md#h-06--diffusion-des-tiles)) : sources (téléchargement avec reprise), dérivés (GeoPackage, paquets de relief, carreaux de 1 km), référence nationale par zone, un processus `chaine` par département, contrôle croisé (raccords entre départements), graphe routier national, structure CCH, index national, carte de fond, liste des paquets et masque du monde, puis publication. Le manifeste est **compilé dans le binaire** : le digest de l'image fixe les sources.

```sh
datachain --sources /donnees/sources --tiles /donnees/tiles --publication <id> [--zones D029,D974] [--processus 2 --threads 8]
```

```text
sources/<édition>/<fichier>            fichiers du manifeste (PVC « sources »)
sources/derives/{gpkg,relief,insee}/   dérivés, réutilisés d'une publication à l'autre
tiles/<id>.partiel/                    publication en cours (PVC « tiles »)
tiles/<id>/departements/D029/…         publication terminée, avec graphe.bin, cch.bin, index.bin, carte/, paquets.bin, monde.bin, MANIFESTE (empreinte par département, du graphe, de la CCH, de l'index, de la carte, des paquets et du monde) et COMPLET
```

**Départements repris d'une publication à l'autre** : chaque département produit porte une clé (`CLE`, hash de ses sources, du relief et de la référence nationale de sa zone, des carreaux de l'INSEE, de la version de sa production et de l'empreinte de l'essai de Brest). Un département de même clé dans une autre publication du volume, complète ou interrompue, est repris par liens physiques : une nouvelle image qui ne change que le graphe ne refait que le graphe (Finistère : 36 s au lieu de 314). Une modification de la sortie d'un département change l'empreinte de Brest ; si Brest ne la voit pas (outre-mer, montagne…), monter `reutilisation::VERSION`. `datachain --adopter --publication <id>` écrit les clés d'une publication produite par une image antérieure au même code de département.

**Contrôle croisé et graphe repris** de même : ils ne lisent que les tiles, et une publication complète porte à sa racine une clé d'ensemble (`CLE`), hash des empreintes de ses départements (leur contenu produit), de `reutilisation::VERSION_ENSEMBLE` et de l'empreinte du graphe de Brest. Une publication de même clé d'ensemble prête son `graphe.bin` et ses journaux de contrôle et de graphe par liens physiques : une nouvelle image qui ne change pas les tiles publie la France en quelques minutes au lieu de 2 h (contrôle 1 h 15, graphe 45 min), Finistère en 0,5 s au lieu de 290. Si le contrôle ou le graphe change sans que le graphe de Brest le voie, monter `VERSION_ENSEMBLE`. L'**index national** ne dépend lui aussi que des tiles : il est repris d'une publication complète de même clé d'ensemble qui en a un lisible, cherché à part (les publications d'avant l'index gardent leur contrôle et leur graphe), sinon lu. La **structure CCH** ne dépend que du graphe : elle est reprise d'une publication complète dont la ligne `graphe` du MANIFESTE est la même, après vérification de son empreinte (ligne `cch`), sinon construite. La **carte de fond** de même, si elle est finie et de la même version (`carte::VERSION`, à monter à tout changement de sa sortie). `--adopter` écrit aussi cette clé dans une publication complète.

Une fois la publication complète (ou déjà là), le Job **supprime les anciennes** : il garde la courante et la plus récente des autres (`--garder 1` : les pods de la version précédente la servent encore pendant la bascule), supprime les autres publications complètes et les `.partiel` sans écriture depuis 24 h ; une production en cours n'est jamais touchée.

Chaque résultat est écrit à part puis renommé : un pod tué reprend où il en était ; une publication complète relancée sort aussitôt. Finistère seul : 351 s, 7,8 Go de mémoire (2 processus de 8 threads).

Image `ghcr.io/labatailledefrance/beta1-datachain` (48 Mo), publiée et signée par la CI après fusion : base `dhi.io/static`, non root, système de fichiers en lecture seule possible ; HTTPS par rustls et les certificats racines embarqués.

## Licences

Données : Licence Ouverte Etalab 2.0 (IGN, INSEE). Code : AGPL-3.0-or-later. Contribution : [CONTRIBUTING.md](https://github.com/labatailledefrance/.github/blob/main/CONTRIBUTING.md).
