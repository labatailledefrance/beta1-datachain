//! Sources et chaîne de production des tiles de La Bataille de France.
//!
//! - Sources : le **manifeste** ([`manifeste`]), l'équivalent d'un lockfile
//!   pour les données (URL, taille, empreintes), son rafraîchissement depuis le
//!   service de l'IGN ([`inventaire`]) et le téléchargement avec reprise et
//!   contrôle d'intégrité ([`telechargement`]).
//! - Chaîne (portée de P-26) : GeoPackage de la BD TOPO ([`gpkg`]), paquets de
//!   relief du RGE ALTI ([`relief`], [`depot`]), sans la surface de la mer
//!   ([`fonds`]), référence nationale des
//!   communes et des côtes ([`national`]), production d'un département
//!   ([`chaine`]) et ses rapports ([`rapports`]), contrôle des raccords entre
//!   départements ([`controle`]).
//! - Après les départements : graphe routier national, ordre CCH compris
//!   ([`graphe`]), index ([`index`]), carte ([`carte`]), liste des paquets
//!   ([`paquets`]) ; masque des terres du monde ([`monde`]).

pub mod empreinte;
pub mod erreur;
pub mod inventaire;
pub mod manifeste;
pub mod telechargement;

pub mod aec;
pub mod altitudes;
pub mod carte;
pub mod cch;
pub mod chaine;
pub mod communes;
pub mod controle;
pub mod depot;
pub mod derives;
pub mod emprise;
pub mod fonds;
pub mod fragments;
pub mod geo;
pub mod gpkg;
pub mod graphe;
pub mod grib;
pub mod index;
pub mod lieux;
pub mod mairies;
pub mod marees;
pub mod marquage;
pub mod mesure;
pub mod meteo;
pub mod monde;
pub mod national;
pub mod nettoyage;
pub mod objets;
pub mod orchestre;
pub mod paquets;
pub mod ponts;
pub mod population;
pub mod portes;
pub mod rails;
pub mod rangement;
pub mod rapports;
pub mod raster;
pub mod relief;
pub mod reutilisation;
pub mod tabliers;
pub mod tuile;
pub mod zone;

#[cfg(test)]
mod tests;

/// Rend la place réservée en trop : `zstd::bulk::compress` réserve la taille
/// du pire cas (2 Mo pour un relief comprimé à 130 ko) et la garde.
pub fn serre(mut v: Vec<u8>) -> Vec<u8> {
    v.shrink_to_fit();
    v
}

/// Compresse en zstd au niveau donné, sans place réservée en trop.
pub fn zst(brut: &[u8], niveau: i32) -> erreur::Res<Vec<u8>> {
    use erreur::Contexte;
    Ok(serre(zstd::bulk::compress(brut, niveau).ctx("compression zstd")?))
}
