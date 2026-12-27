#!/usr/bin/env bash
# Jeu d'essai de Brest : 25 tiles (5 × 5 km) autour du centre-ville, et celles où
# la partie commence (Ouessant, la flotte au mouillage, une batterie à
# Roscanvel), produites depuis les vraies sources du Finistère, et leur empreinte comparée à
# essais/brest.empreinte ; puis leur graphe routier (ordre CCH compris),
# comparé à essais/brest-graphe.empreinte, et leur index national, comparé à
# essais/brest-index.empreinte, leurs voies ferrées, comparées à
# essais/brest-rails.empreinte, et leur carte de fond, comparée à
# essais/brest-carte.empreinte ; puis la liste de leurs paquets, comparée à
# essais/brest-paquets.empreinte, et le masque du monde (Natural Earth),
# comparé à essais/monde.empreinte, et leurs lieux, communes et fragments,
# comparés à essais/brest-lieux.empreinte, essais/brest-communes.empreinte et
# essais/brest-fragments.empreinte. La CI le lance à chaque PR.
#
#   essais/brest.sh preparer DOSSIER   sources → entrées (GeoPackage, relief réduit, national) ; ~5 Go téléchargés
#   essais/brest.sh verifier DOSSIER   entrées → tiles, comparées à l'empreinte attendue
#   essais/brest.sh archiver DOSSIER   tiles et dérivés, en publication → DOSSIER/essai-brest.tar.zst, la même archive
#                                      pour la même sortie
#
# Une modification voulue de la sortie de la chaîne met à jour
# essais/brest.empreinte dans la même PR, comme un test de référence ; toutes les empreintes
# sont comparées avant d'échouer.
set -euo pipefail

ICI=$(cd "$(dirname "$0")" && pwd)
RACINE=$(dirname "$ICI")
BIN=${BIN:-$RACINE/target/release}
ETAPE=${1:?preparer, verifier ou archiver}
D=${2:?dossier de travail}
# Boîte du relief gardé (km Lambert-93) : les tiles d'essai et une marge de 15 km.
BOITE=84,6807,163,6865
# Tiles d'un rectangle : x0 x1 y0 y1.
bloc() { for x in $(seq "$1" "$2"); do for y in $(seq "$3" "$4"); do printf 'x%s_y%s,' "$x" "$y"; done; done; }
# Brest ; Ouessant ; le mouillage de la flotte, en mer d'Iroise ; la batterie de Roscanvel.
TILES=$(bloc 144 148 6836 6840; bloc 99 106 6845 6850; bloc 114 126 6822 6829; bloc 143 145 6826 6828)
TILES=${TILES%,}

# Lance une commande et compare l'empreinte qu'elle affiche (ligne « empreinte … ») à celle
# d'essais/<fichier>.empreinte, sans s'arrêter : un seul passage de la CI donne toutes les
# valeurs à mettre à jour. Une commande en échec est un écart.
ECARTS=
comparer() {
  local nom=$1 fichier=$2 obtenue attendue
  shift 2
  attendue=$(tr -d '[:space:]' < "$ICI/$fichier.empreinte")
  if ! obtenue=$("$@" | awk '$1 == "empreinte" { print $2 }'); then
    obtenue="commande en échec"
  fi
  echo "$nom : $obtenue (attendu : $attendue)"
  if [ "$obtenue" != "$attendue" ]; then
    ECARTS="$ECARTS $nom"
  fi
}

case $ETAPE in
  preparer)
    mkdir -p "$D/entrees/relief"
    "$BIN/sources" --manifeste "$RACINE/sources/manifeste.csv" telecharger --destination "$D/sources" \
      --zones D029,FRANCE --editions BDTOPO,RGEALTI,FILOSOFI_2021_CARREAUX_200M,NATURALEARTH_5-1-2_10M_LAND
    "$BIN/chaine" extraire --source "$D"/sources/BDTOPO_*_D029_*/*.7z --sortie "$D/entrees/D029.gpkg"
    for pas in 1M 5M; do
      p=$(tr M m <<<"$pas")
      "$BIN/chaine" relief --source "$D"/sources/RGEALTI_2-0_${pas}_ASC_*_D029_*/*.7z \
        --sortie "$D/entrees/relief/z0_${p}_D029.rel" --boite "$BOITE"
    done
    "$BIN/chaine" national --source "$D/entrees/D029.gpkg" --sortie "$D/entrees/national-z0.bin"
    cp "$D"/sources/FILOSOFI_2021_CARREAUX_200M/*.parquet "$D/entrees/carreaux-200m.parquet"
    cp "$D"/sources/NATURALEARTH_5-1-2_10M_LAND/ne_10m_land.shp "$D/entrees/"
    # Les archives ne servent plus : place libérée sur le runner.
    rm -rf "$D/sources"
    ;;
  verifier)
    rm -rf "$D/sortie"
    "$BIN/chaine" departement --gpkg "$D/entrees/D029.gpkg" --dept 29 --zone 0 \
      --national "$D/entrees/national-z0.bin" --relief "$D/entrees/relief" \
      --insee200 "$D/entrees/carreaux-200m.parquet" \
      --sortie "$D/sortie" --etiquette essai-brest --essai "$TILES"
    "$BIN/chaine" controle "$D/sortie"
    comparer tiles brest cat "$D/sortie/controles.txt"
    comparer graphe brest-graphe "$BIN/chaine" graphe --sortie "$D/graphe.bin" "$D/sortie"
    comparer cch brest-cch "$BIN/chaine" cch --graphe "$D/graphe.bin" --sortie "$D/cch.bin"
    comparer index brest-index "$BIN/chaine" index --sortie "$D/index.bin" "$D/sortie"
    comparer rails brest-rails "$BIN/chaine" rails --sortie "$D/rails.bin" "$D/sortie"
    comparer carte brest-carte "$BIN/chaine" carte --sortie "$D/carte" "$D/sortie"
    # La liste des paquets nomme les départements par leur dossier.
    mkdir -p "$D/depts" && ln -sfn ../sortie "$D/depts/D029"
    comparer paquets brest-paquets "$BIN/chaine" paquets --sortie "$D/paquets.bin" "$D/depts/D029"
    comparer monde monde "$BIN/chaine" monde --source "$D/entrees/ne_10m_land.shp" --sortie "$D/monde.bin"
    comparer lieux brest-lieux "$BIN/chaine" lieux --sortie "$D/lieux.bin" \
      --national "$D/entrees/national-z0.bin" "$D/sortie"
    comparer communes brest-communes "$BIN/chaine" communes --sortie "$D/communes.bin" \
      --national "$D/entrees/national-z0.bin" "$D/sortie"
    comparer fragments brest-fragments "$BIN/chaine" fragments --sortie "$D/fragments.bin" "$D/sortie"
    if [ -n "$ECARTS" ]; then
      echo "empreintes différentes :$ECARTS" >&2
      exit 1
    fi
    ;;
  archiver)
    # Une publication comme celles du serveur de données (src/bin/datachain.rs), sans marées : le serveur du jeu l'ouvre
    # telle quelle. Sous essai-ci/, où les essais des autres dépôts la cherchent.
    P=$D/publication
    rm -rf "$P"
    mkdir -p "$P/departements/D029"
    cp -r "$D/sortie/paquets" "$P/departements/D029/"
    cp -r "$D"/{graphe,cch,rails,index,paquets,monde,lieux,communes,fragments}.bin "$D/carte" "$P/"
    lire() { tr -d '[:space:]' < "$ICI/$1.empreinte"; }
    {
      echo "publication $(cat "$ICI"/*.empreinte | sha256sum | cut -c1-16)"
      echo "version $(sed -n 's/^version = "\(.*\)"/\1/p' "$RACINE/Cargo.toml" | head -n 1)"
      echo "D029 $(lire brest | cut -c1-16)"
      for x in graphe cch index rails carte paquets; do echo "$x $(lire "brest-$x")"; done
      echo "rails-version $(sed -n 's/^pub const VERSION: u32 = \([0-9]*\);/\1/p' "$RACINE/src/rails.rs")"
      echo "monde $(lire monde)"
      for x in lieux communes fragments; do echo "$x $(lire "brest-$x")"; done
    } > "$P/MANIFESTE"
    : > "$P/COMPLET"
    cat "$P/MANIFESTE"
    tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --transform='s,^,essai-ci/,' -C "$D" -cf - \
      publication | zstd -q -19 -T1 -f -o "$D/essai-brest.tar.zst"
    ls -l "$D/essai-brest.tar.zst"
    ;;
  *)
    echo "étape inconnue : $ETAPE (preparer, verifier ou archiver)" >&2
    exit 2
    ;;
esac
