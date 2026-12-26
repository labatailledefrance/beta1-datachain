//! Lecture des couches de la BD TOPO utiles au jeu, en structures compactes.
//!
//! Les chaînes de caractères des énumérations deviennent des octets selon des
//! listes fixes (ordre stable) ; une valeur inconnue vaut 255 et est comptée.
//! Toutes les couches sont lues en parallèle (une connexion par couche).

use crate::erreur::Res;
use crate::gpkg::{self, Geom, Ligne, Objet, Polygone, Val};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

// Codes des énumérations : ceux du format des tiles (ordre figé).
pub use beta1_common::tile::codes::{
    BUILDING_NATURES as NATURES_BAT, CYCLE_LANES as AMENAGEMENTS_CYCLABLES, DIRECTIONS as SENS,
    LIGHT_VEHICLE_ACCESS as ACCES_VL, PLACE_KINDS as TYPES_LIEUX, ROAD_CLASSES as CLASSEMENTS,
    ROAD_NATURES as NATURES_ROUTE, UNKNOWN as INCONNU, USAGES, VEGETATION, WATERCOURSE_WIDTHS as CLASSES_LARGEUR, code,
};

pub struct Batiment {
    pub id: u64,
    pub polys: Vec<Polygone>,
    pub nature: u8,
    pub usage1: u8,
    pub usage2: u8,
    pub leger: bool,
    pub hauteur_dm: Option<u32>,
    pub etages: Option<u32>,
    pub logements: Option<u32>,
    /// Hauteur du toit (altitudes maximale − minimale du toit), dm.
    pub toit_dm: Option<u32>,
    /// Matériaux des murs et de la toiture (codes à deux chiffres, 255 = inconnu).
    pub materiaux: Option<(u8, u8)>,
    pub cx: f64,
    pub cy: f64,
    pub emprise: f64,
}

impl Batiment {
    /// Plancher (m²) : niveaux = étages, sinon hauteur / 3 m (P-05).
    pub fn plancher(&self) -> f64 {
        let niv = match (self.etages, self.hauteur_dm) {
            (Some(e), _) if e > 0 => e as f64,
            (_, Some(h)) => (h as f64 / 30.0).round().max(1.0),
            _ => 1.0,
        };
        self.emprise * niv
    }
    pub fn residentiel(&self) -> bool {
        self.usage1 == 0 || self.usage2 == 0 || self.logements.unwrap_or(0) > 0
    }
}

pub struct Route {
    pub id: u64,
    pub ligne: Ligne,
    pub nature: u8,
    pub importance: u8,
    pub pos_sol: i8,
    pub largeur_dm: u16,
    pub voies: u8,
    pub sens: u8,
    pub acces_vl: u8,
    pub urbain: bool,
    pub vitesse: u8,
    pub poids_dt: u16,   // restriction de poids total, en dixièmes de tonne (0 = aucune)
    pub hauteur_dm: u16, // restriction de hauteur
    pub largeur_r_dm: u16,
    pub fictif: bool,
    /// Classement administratif ([`CLASSEMENTS`]) : sa première partie.
    pub classement: u8,
    /// Numéro (« D789 »), vide pour une voie communale.
    pub numero: String,
    /// Aménagements cyclables à gauche puis à droite : (type, sens).
    pub cyclable: [(u8, u8); 2],
    /// Voie réservée aux bus : sens ([`SENS`]).
    pub bus: u8,
}

pub struct VoieFerree {
    pub id: u64,
    pub ligne: Ligne,
    pub pos_sol: i8,
    pub electrifiee: bool,
    pub voies: u8,
    pub nature: u8,
}

pub struct Construction {
    pub id: u64,
    pub geom: Geom,
    pub nature: String,
    pub toponyme: String,
}

pub struct Surface {
    pub polys: Vec<Polygone>,
    pub classe: u8,
}

pub struct LigneLarge {
    pub ligne: Ligne,
    pub demi: f64,
    pub classe: u8,
}

pub struct Commune {
    pub code: String,
    pub nom: String,
    pub dept: String,
    pub population: u32,
    pub polys: Vec<Polygone>,
}

pub struct Lieu {
    pub id: u64,
    pub type_: u8,
    pub nom: String,
    pub detail: String,
    pub geom: Geom,
    pub insee: String,
}

pub struct Donnees {
    pub batiments: Vec<Batiment>,
    pub bat_ecartes: usize,
    pub routes: Vec<Route>,
    pub voies: Vec<VoieFerree>,
    pub constructions: Vec<Construction>,
    pub vegetation: Vec<Surface>,
    pub haies: Vec<LigneLarge>,
    pub eaux_surf: Vec<Surface>,
    pub eaux_lin: Vec<LigneLarge>,
    pub estran: Vec<Surface>,
    pub communes: Vec<Commune>,
    pub lieux: Vec<Lieu>,
    pub inconnus: Vec<(String, usize)>,
    pub ms: Vec<(String, f64, usize)>,
}

fn polys(g: Geom) -> Vec<Polygone> {
    match g {
        Geom::Polygones(p) => p,
        _ => Vec::new(),
    }
}

fn lignes(g: Geom) -> Vec<Ligne> {
    match g {
        Geom::Lignes(l) => l,
        _ => Vec::new(),
    }
}

/// Surface (trous déduits) et centroïde, formule du lacet (P-05).
pub fn surface_centroide(ps: &[Polygone]) -> (f64, f64, f64) {
    let (mut at, mut cx, mut cy) = (0.0, 0.0, 0.0);
    for p in ps {
        for anneau in p {
            if anneau.len() < 3 {
                continue;
            }
            let (x0, y0) = (anneau[0][0], anneau[0][1]);
            let (mut a, mut sx, mut sy) = (0.0, 0.0, 0.0);
            let k = anneau.len();
            for i in 0..k {
                let (p1, p2) = (anneau[i], anneau[(i + 1) % k]);
                let (ax, ay, bx, by) = (p1[0] - x0, p1[1] - y0, p2[0] - x0, p2[1] - y0);
                let c = ax * by - bx * ay;
                a += c;
                sx += (ax + bx) * c;
                sy += (ay + by) * c;
            }
            // L'anneau extérieur et les trous ont des orientations opposées
            // en GeoPackage ; on somme les aires signées.
            at += a / 2.0;
            cx += sx / 6.0 + x0 * a / 2.0;
            cy += sy / 6.0 + y0 * a / 2.0;
        }
    }
    if at.abs() < 1e-9 {
        let b = Geom::Polygones(ps.to_vec()).bbox();
        return (0.0, (b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    }
    (at.abs(), cx / at, cy / at)
}

/// Départements des villes à arrondissements : Marseille, Lyon et Paris.
pub const ARRONDISSEMENTS: [&str; 3] = ["D013", "D069", "D075"];

/// Communes ; à Paris, Lyon et Marseille, les arrondissements.
pub fn lire_communes(chemin: &Path) -> Res<Vec<Commune>> {
    let cm_o =
        gpkg::lire(chemin, "commune", &["code_insee", "nom_officiel", "code_insee_du_departement", "population"], "")?;
    let ar_o = gpkg::lire(
        chemin,
        "arrondissement_municipal",
        &["code_insee", "nom_officiel", "code_insee_de_la_commune_de_rattach", "population"],
        "",
    )?;
    let mut communes: Vec<Commune> = Vec::new();
    let avec_arr: std::collections::BTreeSet<String> = ar_o.iter().map(|o| o.att[2].s().to_string()).collect();
    for Objet { geom, att, .. } in cm_o {
        if avec_arr.contains(att[0].s()) {
            continue;
        }
        let code = att[0].s().to_string();
        // Outre-mer : département sur trois chiffres, tiré du code INSEE.
        let dept = if code.starts_with("97") { code[..3].to_string() } else { att[2].s().to_string() };
        communes.push(Commune {
            dept,
            code,
            nom: att[1].s().into(),
            population: att[3].i().unwrap_or(0) as u32,
            polys: polys(geom),
        });
    }
    for Objet { geom, att, .. } in ar_o {
        let code = att[0].s().to_string();
        communes.push(Commune {
            dept: code[..2].to_string(),
            code,
            nom: att[1].s().into(),
            population: att[3].i().unwrap_or(0) as u32,
            polys: polys(geom),
        });
    }
    if communes.is_empty() {
        // Saint-Barthélemy et Saint-Martin : une collectivité, sans commune ni
        // population dans la BD TOPO (ordre de grandeur de l'INSEE, à vérifier).
        for Objet { geom, att, .. } in
            gpkg::lire(chemin, "collectivite_territoriale", &["code_insee", "nom_officiel"], "")?
        {
            let code = att[0].s().to_string();
            let population = match code.as_str() {
                "977" => 11_000,
                "978" => 31_500,
                _ => continue,
            };
            communes.push(Commune { dept: code.clone(), code, nom: att[1].s().into(), population, polys: polys(geom) });
        }
    }
    communes.sort_by(|a, b| a.code.cmp(&b.code));
    Ok(communes)
}

/// Filtre des couches dont on ne garde que les objets en service.
const EN_SERVICE: &str = "etat_de_l_objet = 'En service' or etat_de_l_objet is null";

/// Une couche lue, avec l'instant où sa lecture a commencé.
type Lu<T> = (T, Instant);

/// Objets bruts d'une couche.
type Couche = Res<Vec<Objet>>;

/// Lit avec `f`, en notant l'instant du début.
fn chronometrer<T>(f: impl FnOnce() -> T) -> Lu<T> {
    let t = Instant::now();
    (f(), t)
}

/// Nom de l'étape, durée en ms depuis `t`, nombre d'objets lus.
fn chrono(nom: &str, t: Instant, n: usize) -> (String, f64, usize) {
    (nom.to_string(), t.elapsed().as_secs_f64() * 1e3, n)
}

/// Compte une valeur d'énumération inconnue d'une couche.
fn noter(inconnus: &mut BTreeMap<String, usize>, couche: &str, v: &Val, c: u8) {
    if c == INCONNU {
        *inconnus.entry(format!("{couche}:{}", v.s())).or_default() += 1;
    }
}

/// Couches brutes de la BD TOPO, lues en parallèle.
struct Couches {
    bat: Lu<Couche>,
    routes: Lu<Couche>,
    voies: Lu<Couche>,
    constr: Lu<Couche>,
    veg: Lu<Couche>,
    haies: Lu<Couche>,
    /// Surfaces hydrographiques, tronçons hydrographiques, estran.
    eaux: Lu<(Couche, Couche, Couche)>,
    communes: Lu<Res<Vec<Commune>>>,
    /// Zones d'activité, équipements de transport, aérodromes, pistes.
    lieux: Lu<(Couche, Couche, Couche, Couche)>,
}

/// Lit toutes les couches en parallèle (une connexion par couche).
fn lire_couches(chemin: &Path) -> Couches {
    let ((bat, routes), ((voies, constr), ((veg, haies), ((eaux, communes), lieux)))) = rayon::join(
        || {
            rayon::join(
                || chronometrer(|| gpkg::lire(chemin, "batiment", COLONNES_BATIMENT, "")),
                || chronometrer(|| gpkg::lire(chemin, "troncon_de_route", COLONNES_ROUTE, EN_SERVICE)),
            )
        },
        || {
            rayon::join(
                || {
                    rayon::join(
                        || chronometrer(|| gpkg::lire(chemin, "troncon_de_voie_ferree", COLONNES_VOIE, EN_SERVICE)),
                        || chronometrer(|| lire_constructions(chemin)),
                    )
                },
                || {
                    rayon::join(
                        || {
                            rayon::join(
                                || chronometrer(|| gpkg::lire(chemin, "zone_de_vegetation", &["nature"], "")),
                                || chronometrer(|| gpkg::lire(chemin, "haie", &["largeur"], "")),
                            )
                        },
                        || {
                            rayon::join(
                                || {
                                    rayon::join(
                                        || chronometrer(|| lire_eaux(chemin)),
                                        || chronometrer(|| lire_communes(chemin)),
                                    )
                                },
                                || chronometrer(|| lire_lieux(chemin)),
                            )
                        },
                    )
                },
            )
        },
    );
    Couches { bat, routes, voies, constr, veg, haies, eaux, communes, lieux }
}

/// Colonnes lues des bâtiments (l'état est filtré à la conversion).
const COLONNES_BATIMENT: &[&str] = &[
    "cleabs",
    "nature",
    "usage_1",
    "usage_2",
    "construction_legere",
    "hauteur",
    "nombre_d_etages",
    "nombre_de_logements",
    "etat_de_l_objet",
    "altitude_minimale_toit",
    "altitude_maximale_toit",
    "materiaux_des_murs",
    "materiaux_de_la_toiture",
];

/// Colonnes lues des tronçons de route.
const COLONNES_ROUTE: &[&str] = &[
    "cleabs",
    "nature",
    "importance",
    "position_par_rapport_au_sol",
    "largeur_de_chaussee",
    "nombre_de_voies",
    "sens_de_circulation",
    "acces_vehicule_leger",
    "urbain",
    "vitesse_moyenne_vl",
    "restriction_de_poids_total",
    "restriction_de_hauteur",
    "restriction_de_largeur",
    "fictif",
    "cpx_classement_administratif",
    "cpx_numero",
    "amenagement_cyclable_gauche",
    "sens_amenagement_cyclable_gauche",
    "amenagement_cyclable_droit",
    "sens_amenagement_cyclable_droit",
    "reserve_aux_bus",
];

/// Colonnes lues des tronçons de voie ferrée.
const COLONNES_VOIE: &[&str] = &["cleabs", "position_par_rapport_au_sol", "electrifie", "nombre_de_voies", "nature"];

/// Constructions linéaires puis surfaciques.
fn lire_constructions(chemin: &Path) -> Couche {
    gpkg::lire(chemin, "construction_lineaire", &["cleabs", "nature", "toponyme"], EN_SERVICE).and_then(|mut a| {
        a.extend(gpkg::lire(chemin, "construction_surfacique", &["cleabs", "nature", "toponyme"], EN_SERVICE)?);
        Ok(a)
    })
}

/// Surfaces hydrographiques, tronçons hydrographiques, estran.
fn lire_eaux(chemin: &Path) -> (Couche, Couche, Couche) {
    let s = gpkg::lire(chemin, "surface_hydrographique", &["nature", "position_par_rapport_au_sol"], "");
    let l = gpkg::lire(
        chemin,
        "troncon_hydrographique",
        &["classe_de_largeur", "position_par_rapport_au_sol", "fictif"],
        "",
    );
    let e = gpkg::lire(chemin, "zone_d_estran", &["nature"], "");
    (s, l, e)
}

/// Zones d'activité, équipements de transport, aérodromes, pistes.
fn lire_lieux(chemin: &Path) -> (Couche, Couche, Couche, Couche) {
    let z = gpkg::lire(
        chemin,
        "zone_d_activite_ou_d_interet",
        &["cleabs", "nature", "nature_detaillee", "toponyme", "insee_commune", "categorie"],
        "",
    );
    let e = gpkg::lire(
        chemin,
        "equipement_de_transport",
        &["cleabs", "nature", "nature_detaillee", "toponyme", "insee_commune"],
        "",
    );
    let a = gpkg::lire(chemin, "aerodrome", &["cleabs", "nature", "toponyme", "code_icao"], "");
    let p = gpkg::lire(chemin, "piste_d_aerodrome", &["cleabs", "nature", "fonction"], "");
    (z, e, a, p)
}

/// Lit les couches utiles de la BD TOPO d'un GeoPackage et les convertit.
pub fn lire(chemin: &Path) -> Res<Donnees> {
    let c = lire_couches(chemin);
    let mut ms = Vec::new();
    let mut inconnus: BTreeMap<String, usize> = Default::default();

    let (bat_o, t) = c.bat;
    let bat_o = bat_o?;
    let nb_bat_lus = bat_o.len();
    let (batiments, bat_ecartes) = batiments(bat_o, &mut inconnus);
    ms.push(chrono("batiment", t, nb_bat_lus));

    let (rt_o, t) = c.routes;
    let rt_o = rt_o?;
    let n = rt_o.len();
    let routes = routes(rt_o, &mut inconnus);
    ms.push(chrono("troncon_de_route", t, n));

    let (vf_o, t) = c.voies;
    let vf_o = vf_o?;
    let n = vf_o.len();
    let voies = voies(vf_o);
    ms.push(chrono("troncon_de_voie_ferree", t, n));

    let (co_o, t) = c.constr;
    let co_o = co_o?;
    let n = co_o.len();
    let constructions: Vec<Construction> = co_o
        .into_iter()
        .map(|Objet { geom, att, .. }| Construction {
            id: gpkg::cle(&att[0]),
            geom,
            nature: att[1].s().to_string(),
            toponyme: att[2].s().to_string(),
        })
        .collect();
    ms.push(chrono("construction_lineaire+surfacique", t, n));

    let (vg_o, t1) = c.veg;
    let (hs_o, t2) = c.haies;
    let (vg_o, hs_o) = (vg_o?, hs_o?);
    let n = vg_o.len();
    let vegetation = vegetation(vg_o, &mut inconnus);
    ms.push(chrono("zone_de_vegetation", t1, n));
    let n = hs_o.len();
    let haies_v = haies(hs_o);
    ms.push(chrono("haie", t2, n));

    let ((sh_o, th_o, es_o), t) = c.eaux;
    let (sh_o, th_o, es_o) = (sh_o?, th_o?, es_o?);
    let n = sh_o.len() + th_o.len() + es_o.len();
    let (eaux_surf, eaux_lin) = eaux(sh_o, th_o);
    let estran = es_o.into_iter().map(|o| Surface { polys: polys(o.geom), classe: 3 }).collect();
    ms.push(chrono("hydrographie+estran", t, n));

    let (communes, t) = c.communes;
    let communes = communes?;
    let n = communes.len();
    ms.push(chrono("commune+arrondissement", t, n));

    let ((zo, eq, ae, pi), t) = c.lieux;
    let (zo, eq, ae, pi) = (zo?, eq?, ae?, pi?);
    let n = zo.len() + eq.len() + ae.len() + pi.len();
    let lieux = lieux([zo, eq, ae, pi], &constructions);
    ms.push(chrono("lieux", t, n));

    Ok(Donnees {
        batiments,
        bat_ecartes,
        routes,
        voies,
        constructions,
        vegetation,
        haies: haies_v,
        eaux_surf,
        eaux_lin,
        estran,
        communes,
        lieux,
        inconnus: inconnus.into_iter().collect(),
        ms,
    })
}

/// Bâtiments « En service » (comme P-05) ; et le nombre d'écartés (hors service, sans
/// polygone).
fn batiments(bat_o: Vec<Objet>, inconnus: &mut BTreeMap<String, usize>) -> (Vec<Batiment>, usize) {
    let mut batiments = Vec::with_capacity(bat_o.len());
    let mut bat_ecartes = 0;
    for Objet { geom, att, .. } in bat_o {
        if !(att[8].s() == "En service" || matches!(att[8], Val::Nul)) {
            bat_ecartes += 1;
            continue;
        }
        let ps = polys(geom);
        if ps.is_empty() {
            bat_ecartes += 1;
            continue;
        }
        let (emprise, cx, cy) = surface_centroide(&ps);
        let nature = code(NATURES_BAT, att[1].s());
        noter(inconnus, "batiment.nature", &att[1], nature);
        let usage1 = code(USAGES, att[2].s());
        noter(inconnus, "batiment.usage_1", &att[2], usage1);
        batiments.push(Batiment {
            id: gpkg::cle(&att[0]),
            polys: ps,
            nature,
            usage1,
            usage2: code(USAGES, att[3].s()),
            leger: att[4].b(),
            hauteur_dm: att[5].f().filter(|h| *h > 0.0).map(|h| (h * 10.0).round() as u32),
            etages: att[6].i().map(|v| v.max(0) as u32),
            logements: att[7].i().map(|v| v.max(0) as u32),
            toit_dm: match (att[9].f(), att[10].f()) {
                (Some(a), Some(b)) if b >= a && b - a < 200.0 => Some(((b - a) * 10.0).round() as u32),
                _ => None,
            },
            materiaux: {
                let m = |v: &Val| v.s().parse::<u8>().unwrap_or(255);
                let c = (m(&att[11]), m(&att[12]));
                (c != (255, 255)).then_some(c)
            },
            cx,
            cy,
            emprise,
        });
    }
    (batiments, bat_ecartes)
}

/// Tronçons de route, un par ligne de la géométrie.
fn routes(rt_o: Vec<Objet>, inconnus: &mut BTreeMap<String, usize>) -> Vec<Route> {
    let mut routes = Vec::with_capacity(rt_o.len());
    for Objet { geom, att, .. } in rt_o {
        let nature = code(NATURES_ROUTE, att[1].s());
        noter(inconnus, "route.nature", &att[1], nature);
        let premier = att[14].s().split('/').next().unwrap_or("");
        let classement = code(CLASSEMENTS, premier);
        noter(inconnus, "route.classement", &att[14], classement);
        let mut cote = |a: usize, couche: &str| {
            let (t, s) = (code(AMENAGEMENTS_CYCLABLES, att[a].s()), code(SENS, att[a + 1].s()));
            noter(inconnus, couche, &att[a], t);
            (t, s)
        };
        let cyclable = [cote(16, "route.cyclable_gauche"), cote(18, "route.cyclable_droit")];
        let bus = code(SENS, att[20].s());
        noter(inconnus, "route.bus", &att[20], bus);
        for l in lignes(geom) {
            routes.push(Route {
                id: gpkg::cle(&att[0]),
                ligne: l,
                nature,
                importance: att[2].i().unwrap_or(7).clamp(0, 9) as u8,
                pos_sol: att[3].i().unwrap_or(0).clamp(-9, 9) as i8,
                largeur_dm: att[4].f().map(|v| (v * 10.0).round() as u16).unwrap_or(0),
                voies: att[5].i().unwrap_or(0).clamp(0, 255) as u8,
                sens: code(SENS, att[6].s()),
                acces_vl: code(ACCES_VL, att[7].s()),
                urbain: att[8].b(),
                vitesse: att[9].i().unwrap_or(0).clamp(0, 255) as u8,
                poids_dt: att[10].f().map(|v| (v * 10.0).round() as u16).unwrap_or(0),
                hauteur_dm: att[11].f().map(|v| (v * 10.0).round() as u16).unwrap_or(0),
                largeur_r_dm: att[12].f().map(|v| (v * 10.0).round() as u16).unwrap_or(0),
                fictif: att[13].b(),
                classement,
                numero: att[15].s().to_owned(),
                cyclable,
                bus,
            });
        }
    }
    routes
}

/// Tronçons de voie ferrée, un par ligne de la géométrie.
fn voies(vf_o: Vec<Objet>) -> Vec<VoieFerree> {
    let mut voies = Vec::new();
    for Objet { geom, att, .. } in vf_o {
        for l in lignes(geom) {
            voies.push(VoieFerree {
                id: gpkg::cle(&att[0]),
                ligne: l,
                pos_sol: att[1].i().unwrap_or(0).clamp(-9, 9) as i8,
                electrifiee: att[2].b(),
                voies: att[3].i().unwrap_or(1).clamp(0, 255) as u8,
                nature: code(
                    &[
                        "Voie ferrée principale",
                        "Voie de service",
                        "LGV",
                        "Tramway",
                        "Métro",
                        "Funiculaire ou crémaillère",
                        "Sans objet",
                    ],
                    att[4].s(),
                ),
            });
        }
    }
    voies
}

/// Zones de végétation ; une nature inconnue vaut la classe 4.
fn vegetation(vg_o: Vec<Objet>, inconnus: &mut BTreeMap<String, usize>) -> Vec<Surface> {
    let mut vegetation = Vec::with_capacity(vg_o.len());
    for Objet { geom, att, .. } in vg_o {
        let c = code(VEGETATION, att[0].s());
        noter(inconnus, "vegetation.nature", &att[0], c);
        vegetation.push(Surface { polys: polys(geom), classe: if c == INCONNU { 4 } else { c } });
    }
    vegetation
}

/// Haies, une par ligne de la géométrie.
fn haies(hs_o: Vec<Objet>) -> Vec<LigneLarge> {
    let mut haies_v = Vec::with_capacity(hs_o.len());
    for Objet { geom, att, .. } in hs_o {
        // Largeur renseignée en m (à vérifier) ; 3 m par défaut (hypothèse).
        let l = att[0].f().filter(|v| *v > 0.0 && *v < 50.0).unwrap_or(3.0);
        for ligne in lignes(geom) {
            haies_v.push(LigneLarge { ligne, demi: l / 2.0, classe: 5 });
        }
    }
    haies_v
}

/// Surfaces et tronçons hydrographiques au sol (ni souterrains, ni fictifs).
fn eaux(sh_o: Vec<Objet>, th_o: Vec<Objet>) -> (Vec<Surface>, Vec<LigneLarge>) {
    let mut eaux_surf = Vec::new();
    for Objet { geom, att, .. } in sh_o {
        if att[1].i().unwrap_or(0) < 0 {
            continue; // souterrain
        }
        let salee = matches!(att[0].s(), "Estuaire" | "Lagune" | "Eau salée");
        eaux_surf.push(Surface { polys: polys(geom), classe: if salee { 2 } else { 1 } });
    }
    let mut eaux_lin = Vec::new();
    for Objet { geom, att, .. } in th_o {
        if att[1].i().unwrap_or(0) < 0 || att[2].b() {
            continue; // souterrain ou fictif
        }
        // Largeur : la classe ne donne qu'un intervalle ; les cours larges
        // ont aussi une surface. Hypothèse : 2 m pour « 0 à 15 m », 15 m
        // au-delà.
        let demi = match att[0].s() {
            "Entre 15 et 50 m" | "Plus de 50 m" => 7.5,
            _ => 1.0,
        };
        for ligne in lignes(geom) {
            eaux_lin.push(LigneLarge { ligne, demi, classe: 1 });
        }
    }
    (eaux_surf, eaux_lin)
}

/// La zone « Mairie » de ce détail est celle d'une commune du jeu : la principale (sans détail, ou l'hôtel de ville), ou
/// celle d'un arrondissement de Paris, Lyon ou Marseille, qui compte comme une commune ([`ARRONDISSEMENTS`]). Les
/// mairies annexes et celles des communes déléguées n'en sont pas.
fn mairie_principale(detail: &str) -> bool {
    matches!(detail, "" | "Hôtel de ville" | "Mairie d'arrondissement")
}

/// Lieux : zones d'activité, équipements de transport, aérodromes, pistes (`[zo, eq, ae, pi]`),
/// puis barrages et écluses parmi les constructions ; triés par (type, identifiant).
fn lieux([zo, eq, ae, pi]: [Vec<Objet>; 4], constructions: &[Construction]) -> Vec<Lieu> {
    let mut lieux = Vec::new();
    for Objet { geom, att, .. } in zo {
        let (nat, det, top) = (att[1].s(), att[2].s(), att[3].s());
        let ty = match nat {
            "Mairie" if mairie_principale(det) => Some(0),
            "Centrale électrique" if det == "Parc éolien" => Some(10),
            "Centrale électrique" => Some(1),
            "Usine" if top.contains("Retraitement") => Some(2),
            "Enceinte militaire" => Some(9),
            "Hôpital" => Some(12),
            "Usine de production d'eau potable" => Some(13),
            "Divers industriel" if det == "Dépôt d'hydrocarbures" => Some(14),
            _ => None,
        };
        if let Some(ty) = ty {
            lieux.push(Lieu {
                id: gpkg::cle(&att[0]),
                type_: ty,
                nom: top.into(),
                detail: det.into(),
                geom,
                insee: att[4].s().into(),
            });
        }
    }
    for Objet { geom, att, .. } in eq {
        let nat = att[1].s();
        let ty = match nat {
            "Port" => Some(3),
            "Gare voyageurs et fret" | "Gare voyageurs uniquement" | "Gare fret uniquement" => Some(4),
            "Gare maritime" => Some(5),
            _ => None,
        };
        if let Some(ty) = ty {
            lieux.push(Lieu {
                id: gpkg::cle(&att[0]),
                type_: ty,
                nom: att[3].s().into(),
                detail: format!("{nat} / {}", att[2].s()),
                geom,
                insee: att[4].s().into(),
            });
        }
    }
    for Objet { geom, att, .. } in ae {
        if att[1].s() == "Aérodrome" || att[1].s() == "Altiport" {
            lieux.push(Lieu {
                id: gpkg::cle(&att[0]),
                type_: 6,
                nom: att[2].s().into(),
                detail: att[3].s().into(),
                geom,
                insee: String::new(),
            });
        }
    }
    for Objet { geom, att, .. } in pi {
        lieux.push(Lieu {
            id: gpkg::cle(&att[0]),
            type_: 7,
            nom: String::new(),
            detail: format!("{} / {}", att[1].s(), att[2].s()),
            geom,
            insee: String::new(),
        });
    }
    for c in constructions {
        let ty = match c.nature.as_str() {
            "Barrage" => Some(8),
            "Ecluse" => Some(11),
            _ => None,
        };
        if let Some(ty) = ty {
            lieux.push(Lieu {
                id: c.id,
                type_: ty,
                nom: c.toponyme.clone(),
                detail: c.nature.clone(),
                geom: c.geom.clone(),
                insee: String::new(),
            });
        }
    }
    lieux.sort_by_key(|l| (l.type_, l.id));
    lieux
}

#[cfg(test)]
mod tests {
    use super::mairie_principale;

    #[test]
    fn mairies_retenues() {
        for detail in ["", "Hôtel de ville", "Mairie d'arrondissement"] {
            assert!(mairie_principale(detail), "{detail}");
        }
        for detail in ["Mairie annexe", "Mairie déléguée"] {
            assert!(!mairie_principale(detail), "{detail}");
        }
    }
}
