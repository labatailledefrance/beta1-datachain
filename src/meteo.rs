//! `chaine meteo` : prévisions réelles de Météo-France → `meteo.bin` (A-11).
//!
//! Source : modèle global **ARPEGE** au quart de degré, publié en données
//! ouvertes sans jeton (Licence Ouverte 2.0) sur le stockage objet de
//! Météo-France (`meteofrance-pnt`). Quatre runs par jour (0, 6, 12 et 18 h
//! UTC), échéances horaires ; on prend les 48 premières heures, dans quatre
//! **paquets** ([`ARPEGE`]) : le temps au sol, la nébulosité de chaque étage,
//! celle de chaque hauteur (d'où le plafond) et le vent en altitude. Le modèle
//! **AROME**, dix fois plus fin, donne le temps de la métropole ([`arome`]) ; celui
//! des vagues, l'état de la mer ([`mer`]).
//!
//! On ne télécharge pas les fichiers entiers, dont les plus gros pèsent deux
//! gigaoctets et demi : on lit les en-têtes de leurs messages, puis seulement les
//! messages utiles ([`paquets`] ; environ 900 Mo par run, dont 560 pour ARPEGE, le
//! globe entier : les messages GRIB ne se découpent pas). Le résultat garde une
//! grille par territoire du jeu.
//!
//! Lancé par le CronJob `meteo` du chart `game`, toutes les heures : rien
//! n'est écrit si `meteo.bin` porte déjà le dernier run publié.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use beta1_common::geodesie::Geo;
use beta1_common::meteo::{Grille, Mesure, Prevision};
use beta1_common::protocol::ETAGES;
use ureq::Agent;

use crate::erreur::{Contexte, Erreur, Res};
use crate::grib::{Champ, Parametre};

mod arome;
mod mer;
mod paquets;

use paquets::Recu;

/// Stockage objet des prévisions de Météo-France.
pub const BASE: &str = "https://meteofrance-pnt.s3.rbx.io.cloud.ovh.net/pnt";
/// Échéances gardées : 0 à 48 h.
pub const ECHEANCES: usize = 49;
const HEURE_MS: i64 = 3_600_000;
/// Écart entre deux runs (ms).
const SIX_HEURES: i64 = 6 * HEURE_MS;

/// Grilles des territoires, au quart de degré (millièmes de degré) : métropole et
/// Corse, Antilles, Guyane, La Réunion, Mayotte, Saint-Pierre-et-Miquelon.
pub const GRILLES: [Grille; 6] = [
    Grille { sud: 41_000, ouest: -5_750, pas: 250, lignes: 43, colonnes: 64 },
    Grille { sud: 14_250, ouest: -63_250, pas: 250, lignes: 17, colonnes: 11 },
    Grille { sud: 2_000, ouest: -54_750, pas: 250, lignes: 17, colonnes: 14 },
    Grille { sud: -22_000, ouest: 54_750, pas: 250, lignes: 7, colonnes: 7 },
    Grille { sud: -13_500, ouest: 44_500, pas: 250, lignes: 6, colonnes: 6 },
    Grille { sud: 46_250, ouest: -57_000, pas: 250, lignes: 6, colonnes: 7 },
];

/// Ce que porte un champ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Quoi {
    /// Vent à 10 m, vers l'est (0) ou vers le nord (1).
    Vent(u8),
    Rafales,
    Temperature,
    Humidite,
    /// Nébulosité totale.
    Nuages,
    /// Précipitations, cumulées depuis le run.
    Precipitations,
    /// Neige, cumulée depuis le run.
    Neige,
    /// Nébulosité d'un étage : bas, moyen, haut.
    Etage(u8),
    /// Nébulosité à la hauteur [`HAUTEURS`]`[k]`.
    AHauteur(u8),
    /// Vent d'un étage, vers l'est (0) ou vers le nord (1).
    VentEtage(u8, u8),
}

/// Paramètre de la discipline 0 (météorologie), tables WMO 4.2 et 4.5 : niveau 1 = surface, 100 = pression (Pa),
/// 103 = hauteur au-dessus du sol (m).
const fn parametre(categorie: u8, numero: u8, niveau: u8, hauteur: u32) -> Parametre {
    Parametre { discipline: 0, categorie, numero, niveau, hauteur }
}

/// Hauteurs (m) où l'on regarde s'il y a des nuages, du sol à 3 000 m : de quoi placer le plafond.
const HAUTEURS: [u32; 9] = [50, 100, 200, 375, 625, 1000, 1500, 2000, 3000];

/// Heures entre deux échéances du vent en altitude : il change lentement.
const PAS_VENT: u32 = 3;

/// Un paquet : son nom, les champs qu'on y prend, et les heures entre deux échéances gardées.
struct Paquet {
    nom: &'static str,
    champs: &'static [(Quoi, Parametre)],
    pas: u32,
}

/// Le temps au sol.
const AU_SOL: Paquet = Paquet {
    nom: "SP1",
    champs: &[
        (Quoi::Vent(0), parametre(2, 2, 103, 10)),
        (Quoi::Vent(1), parametre(2, 3, 103, 10)),
        (Quoi::Rafales, parametre(2, 22, 103, 10)),
        (Quoi::Temperature, parametre(0, 0, 103, 2)),
        (Quoi::Humidite, parametre(1, 1, 103, 2)),
        (Quoi::Nuages, parametre(6, 1, 1, 0)),
        (Quoi::Precipitations, parametre(1, 52, 1, 0)),
        (Quoi::Neige, parametre(1, 66, 1, 0)),
    ],
    pas: 1,
};

/// La nébulosité de chaque étage.
const PAR_ETAGE: Paquet = Paquet {
    nom: "SP2",
    champs: &[
        (Quoi::Etage(0), parametre(6, 3, 1, 0)),
        (Quoi::Etage(1), parametre(6, 4, 1, 0)),
        (Quoi::Etage(2), parametre(6, 5, 1, 0)),
    ],
    pas: 1,
};

/// Celle de chaque hauteur, d'où vient le plafond.
const A_HAUTEUR: Paquet = Paquet {
    nom: "HP2",
    champs: &[
        (Quoi::AHauteur(0), parametre(6, 32, 103, HAUTEURS[0])),
        (Quoi::AHauteur(1), parametre(6, 32, 103, HAUTEURS[1])),
        (Quoi::AHauteur(2), parametre(6, 32, 103, HAUTEURS[2])),
        (Quoi::AHauteur(3), parametre(6, 32, 103, HAUTEURS[3])),
        (Quoi::AHauteur(4), parametre(6, 32, 103, HAUTEURS[4])),
        (Quoi::AHauteur(5), parametre(6, 32, 103, HAUTEURS[5])),
        (Quoi::AHauteur(6), parametre(6, 32, 103, HAUTEURS[6])),
        (Quoi::AHauteur(7), parametre(6, 32, 103, HAUTEURS[7])),
        (Quoi::AHauteur(8), parametre(6, 32, 103, HAUTEURS[8])),
    ],
    pas: 1,
};

/// Le vent en altitude, aux niveaux de pression des hauteurs de `HAUTEURS_VENT` : 850, 500 et 250 hPa.
const EN_ALTITUDE: Paquet = Paquet {
    nom: "IP1",
    champs: &[
        (Quoi::VentEtage(0, 0), parametre(2, 2, 100, 85_000)),
        (Quoi::VentEtage(0, 1), parametre(2, 3, 100, 85_000)),
        (Quoi::VentEtage(1, 0), parametre(2, 2, 100, 50_000)),
        (Quoi::VentEtage(1, 1), parametre(2, 3, 100, 50_000)),
        (Quoi::VentEtage(2, 0), parametre(2, 2, 100, 25_000)),
        (Quoi::VentEtage(2, 1), parametre(2, 3, 100, 25_000)),
    ],
    pas: PAS_VENT,
};

/// Un modèle publié : le dossier de ses fichiers et sa maille, comme ils s'y écrivent, ses fichiers (plage d'échéances,
/// première, dernière), les paquets qu'on y prend.
struct Modele {
    nom: &'static str,
    maille: &'static str,
    fichiers: &'static [(&'static str, u32, u32)],
    paquets: &'static [Paquet],
}

/// ARPEGE au quart de degré : le globe entier.
const ARPEGE: Modele = Modele {
    nom: "arpege",
    maille: "025",
    fichiers: &[("000H024H", 0, 24), ("025H048H", 25, 48)],
    paquets: &[AU_SOL, PAR_ETAGE, A_HAUTEUR, EN_ALTITUDE],
};

impl Modele {
    fn url(&self, run: i64, paquet: &str, plage: &str) -> String {
        let (r, Modele { nom, maille, .. }) = (iso(run), self);
        format!("{BASE}/{r}/{nom}/{maille}/{paquet}/{nom}__{maille}__{paquet}__{plage}__{r}.grib2")
    }

    /// Chaque fichier de chaque paquet.
    fn fichiers(&self) -> impl Iterator<Item = (&'static Paquet, (&'static str, u32, u32))> {
        self.paquets.iter().flat_map(|p| self.fichiers.iter().map(move |f| (p, *f)))
    }

    /// Le run est-il publié en entier ?
    fn publie(&self, agent: &Agent, run: i64) -> Res<bool> {
        for (p, (plage, ..)) in self.fichiers() {
            if paquets::taille(agent, &self.url(run, p.nom, plage))?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Champs du run, jusqu'à l'échéance `heures` ; `prelever` n'en garde que les points du jeu.
    fn recevoir(
        &self,
        agent: &Agent,
        run: i64,
        heures: u32,
        connexions: usize,
        prelever: impl Fn(&Champ) -> Res<Vec<f32>> + Sync,
    ) -> Res<Vec<Recu<Quoi>>> {
        let mut messages = Vec::new();
        for (p, (plage, premiere, derniere)) in self.fichiers().filter(|(_, (_, premiere, _))| *premiere <= heures) {
            let bornes = [premiere, derniere.min(heures)];
            let mut m = paquets::index(agent, &self.url(run, p.nom, plage), connexions, p.champs, bornes)?;
            m.retain(|m| m.a.is_multiple_of(p.pas));
            println!("{} {} {plage} : {} messages", self.nom, p.nom, m.len());
            messages.append(&mut m);
        }
        paquets::recevoir(agent, &messages, connexions, |_, c| prelever(c))
    }
}

/// Heure ISO d'un run (`2026-11-30T06:00:00Z`).
pub fn iso(ms: i64) -> String {
    let s = ms.div_euclid(1000);
    let (jours, sec) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // Date civile (algorithme de H. Hinnant, civil_from_days).
    let z = jours + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", sec / 3600, sec % 3600 / 60, sec % 60)
}

/// Le run à prendre, et s'il a AROME : le dernier que les deux modèles ont publié. AROME paraît une heure ou deux après
/// ARPEGE : s'il a plus d'un run de retard, le dernier d'ARPEGE, seul. Cherché parmi ceux des deux derniers jours.
fn choisir(maintenant: i64, publie: impl Fn(&Modele, i64) -> Res<bool>) -> Res<(i64, bool)> {
    let dernier = maintenant.div_euclid(SIX_HEURES) * SIX_HEURES;
    let mut seul = None;
    for run in (0..8).map(|k| dernier - k * SIX_HEURES) {
        if seul.is_some_and(|s| s - run > SIX_HEURES) {
            break;
        }
        if publie(&ARPEGE, run)? {
            if publie(&arome::AROME, run)? {
                return Ok((run, true));
            }
            seul.get_or_insert(run);
        }
    }
    Ok((seul.ctx("aucun run d'ARPEGE publié depuis deux jours")?, false))
}

/// Une prévision déjà écrite vaut-elle encore, face à celle du run `run` (avec AROME si `fin`) ?
fn vaut_encore(p: &Prevision, run: i64, fin: bool) -> bool {
    p.run > run || p.run == run && (!fin || p.grilles.first() == Some(&arome::METROPOLE))
}

/// Valeurs des points de `grilles`, l'une après l'autre, prélevées dans un champ (point le plus proche ; NaN où il n'a
/// pas de valeur).
fn prelever(c: &Champ, grilles: &[Grille]) -> Res<Vec<f32>> {
    let mut v = Vec::with_capacity(grilles.iter().map(Grille::points).sum());
    for g in grilles {
        for l in 0..usize::from(g.lignes) {
            for k in 0..usize::from(g.colonnes) {
                let p = g.geo(l, k);
                let i = c.grille.indice(p.lat, p.lon).ctx(format!("point {:.2} {:.2} hors du champ", p.lat, p.lon))?;
                v.push(c.valeurs[i]);
            }
        }
    }
    Ok(v)
}

/// Champs reçus, rangés par ce qu'ils portent et leur échéance (heures).
struct Champs {
    par_echeance: BTreeMap<(Quoi, u32), Vec<f32>>,
    /// Facteurs qui ramènent en % la nébulosité totale, celle des étages et celle des hauteurs : selon les paquets, une
    /// fraction ou un pourcentage.
    en_pourcent: [f32; 3],
}

impl Champs {
    /// Range les champs, après avoir vérifié leur intervalle : les cumuls partent du run, les rafales portent sur
    /// l'heure qui précède l'échéance, le reste est instantané.
    fn new(recus: Vec<Recu<Quoi>>, points: usize) -> Res<Champs> {
        let mut par_echeance = BTreeMap::new();
        for Recu { quoi, de, a, valeurs } in recus {
            let attendu = match quoi {
                Quoi::Precipitations | Quoi::Neige => 0,
                Quoi::Rafales => a.saturating_sub(1),
                _ => a,
            };
            if de != attendu {
                return Err(Erreur(format!("{quoi:?} de {de} à {a} h, attendu depuis {attendu} h")));
            }
            if valeurs.len() != points {
                return Err(Erreur(format!("{quoi:?} à {a} h : {} points sur {points}", valeurs.len())));
            }
            par_echeance.insert((quoi, a), valeurs);
        }
        let facteur = |famille: fn(&Quoi) -> bool| {
            let mut valeurs = par_echeance.iter().filter(|((q, _), _)| famille(q)).flat_map(|(_, v)| v);
            if valeurs.any(|v| *v > 1.0 + 1e-3) { 1.0 } else { 100.0 }
        };
        let en_pourcent = [
            facteur(|q| matches!(q, Quoi::Nuages)),
            facteur(|q| matches!(q, Quoi::Etage(_))),
            facteur(|q| matches!(q, Quoi::AHauteur(_))),
        ];
        Ok(Champs { par_echeance, en_pourcent })
    }

    /// Champ de `quoi` à l'échéance `e`, s'il a été reçu.
    fn a(&self, quoi: Quoi, e: u32) -> Res<&[f32]> {
        self.par_echeance.get(&(quoi, e)).map(Vec::as_slice).ctx(format!("{quoi:?} manque à l'échéance {e} h"))
    }

    /// Champ instantané de `quoi` à l'échéance `e` ; AROME ne donne la nébulosité qu'une heure après le run : son échéance 0
    /// reprend la suivante.
    fn instantane(&self, quoi: Quoi, e: u32) -> Res<&[f32]> {
        self.a(quoi, e).or_else(|_| self.a(quoi, e.max(1)))
    }

    /// Cumul de `quoi` pendant l'heure qui finit à `e`, un point après l'autre (mm/h).
    fn par_heure(&self, quoi: Quoi, e: u32) -> Res<Vec<f32>> {
        let fin = self.a(quoi, e)?;
        if e == 1 {
            return Ok(fin.iter().map(|b| b.max(0.0)).collect());
        }
        Ok(fin.iter().zip(self.a(quoi, e - 1)?).map(|(b, a)| (b - a).max(0.0)).collect())
    }

    /// Champ de `quoi`, gardé toutes les `pas` heures jusqu'à `derniere`, à l'échéance `e` : entre les deux qui
    /// l'entourent.
    fn entre(&self, quoi: Quoi, e: u32, pas: u32, derniere: u32) -> Res<Vec<f32>> {
        let avant = e / pas * pas;
        let apres = if avant + pas <= derniere { avant + pas } else { avant };
        let f = (e - avant) as f32 / pas as f32;
        Ok(self.a(quoi, avant)?.iter().zip(self.a(quoi, apres)?).map(|(a, b)| a + (b - a) * f).collect())
    }

    /// Le temps au sol et les nuages à l'échéance `e`, un point après l'autre, sans le vent en altitude.
    ///
    /// Instantanés (vent, température, humidité, nébulosité) : à leur échéance.
    /// Rafales : maximum sur l'heure qui précède l'échéance. Pluie et neige :
    /// cumuls depuis le début du run, différenciés d'une heure à l'autre (mm/h).
    /// L'échéance 0 reprend les rafales et les précipitations de la première heure.
    fn temps(&self, e: u32) -> Res<Vec<Mesure>> {
        let [total, etages, hauteurs] = self.en_pourcent;
        // Heure dont on prend rafales et précipitations : la précédente, la première pour l'échéance 0.
        let h = e.max(1);
        let vent = [self.a(Quoi::Vent(0), e)?, self.a(Quoi::Vent(1), e)?];
        let (temperature, humidite) = (self.a(Quoi::Temperature, e)?, self.a(Quoi::Humidite, e)?);
        let (nuages, rafales) = (self.instantane(Quoi::Nuages, e)?, self.a(Quoi::Rafales, h)?);
        let (precipitations, neige) = (self.par_heure(Quoi::Precipitations, h)?, self.par_heure(Quoi::Neige, h)?);
        let bas_moyens_hauts =
            (0..ETAGES as u8).map(|k| self.instantane(Quoi::Etage(k), e)).collect::<Res<Vec<_>>>()?;
        let profil =
            (0..HAUTEURS.len() as u8).map(|k| self.instantane(Quoi::AHauteur(k), e)).collect::<Res<Vec<_>>>()?;
        let mesure = |k: usize| {
            let v = [vent[0][k], vent[1][k]];
            Mesure {
                vent: v,
                // Au moins le vent moyen.
                rafales: rafales[k].max(v[0].hypot(v[1])),
                temperature: temperature[k] - 273.15,
                humidite: humidite[k],
                nuages: nuages[k] * total,
                // Pluie = précipitations moins la neige.
                pluie: (precipitations[k] - neige[k]).max(0.0),
                neige: neige[k],
                etages: std::array::from_fn(|i| bas_moyens_hauts[i][k] * etages),
                plafond: plafond(std::array::from_fn(|i| profil[i][k] * hauteurs)),
                ..Mesure::default()
            }
        };
        Ok((0..temperature.len()).map(mesure).collect())
    }
}

/// Plafond (m) d'après la nébulosité (%) à chacune des [`HAUTEURS`] : là où, en montant, elle passe la moitié du ciel ;
/// l'infini si elle ne la passe pas.
fn plafond(nebulosite: [f32; HAUTEURS.len()]) -> f32 {
    const MOITIE: f32 = 50.0;
    let Some(k) = nebulosite.iter().position(|&n| n >= MOITIE) else { return f32::INFINITY };
    let ici = HAUTEURS[k] as f32;
    if k == 0 {
        return ici;
    }
    let (dessous, n) = (HAUTEURS[k - 1] as f32, nebulosite[k - 1]);
    dessous + (ici - dessous) * (MOITIE - n) / (nebulosite[k] - n)
}

/// Construit la prévision de `echeances` échéances depuis les champs reçus d'ARPEGE.
fn assembler(run: i64, echeances: usize, recus: Vec<Recu<Quoi>>) -> Res<Prevision> {
    let mut p = Prevision::new(run, HEURE_MS as u32, echeances, GRILLES.to_vec()).ctx("grilles")?;
    let champs = Champs::new(recus, GRILLES.iter().map(Grille::points).sum())?;
    let derniere = echeances as u32 - 1;
    for e in 0..=derniere {
        let vents = (0..ETAGES as u8 * 2)
            .map(|k| champs.entre(Quoi::VentEtage(k / 2, k % 2), e, PAS_VENT, derniere))
            .collect::<Res<Vec<_>>>()?;
        for (k, m) in champs.temps(e)?.into_iter().enumerate() {
            let vents = std::array::from_fn(|i| [vents[2 * i][k], vents[2 * i + 1][k]]);
            let (g, i) = grille_de(k);
            let indice = p.indice(e as usize, g, i);
            p.valeurs[indice] = Mesure { vents, ..m }.quantifier();
        }
    }
    Ok(p)
}

/// (grille, point dans la grille) du point `k` de la suite des grilles.
fn grille_de(mut k: usize) -> (usize, usize) {
    for (g, x) in GRILLES.iter().enumerate() {
        if k < x.points() {
            return (g, k);
        }
        k -= x.points();
    }
    (GRILLES.len() - 1, 0)
}

/// Écrit `sortie/meteo.bin` depuis le dernier run publié ; rend le run (ms UTC)
/// et dit s'il était nouveau.
/// `heures` : dernière échéance gardée (48 au plus ; moins pour un essai).
pub fn executer(sortie: &Path, connexions: usize, heures: u32) -> Res<(i64, bool)> {
    let heures = heures.clamp(1, ECHEANCES as u32 - 1);
    let agent = paquets::agent();
    let maintenant = SystemTime::now().duration_since(UNIX_EPOCH).ctx("horloge")?.as_millis() as i64;
    let (run, fin) = choisir(maintenant, |m, run| m.publie(&agent, run))?;
    let chemin = sortie.join("meteo.bin");
    let existante = fs::read(&chemin).ok().and_then(|b| Prevision::decode(&b).ok());
    if let Some(p) = existante.filter(|p| vaut_encore(p, run, fin)) {
        return Ok((p.run, false));
    }
    let recus = ARPEGE.recevoir(&agent, run, heures, connexions, |c| prelever(c, &GRILLES))?;
    let mut p = assembler(run, heures as usize + 1, recus)?;
    if fin {
        let recus =
            arome::AROME.recevoir(&agent, run, heures, connexions, |c| arome::moyennes(c, &arome::METROPOLE))?;
        p = arome::affiner(&p, recus)?;
    } else {
        eprintln!("AROME en retard de plus d'un run : la métropole à la maille d'ARPEGE");
    }
    p.mers = mer::mers(&agent, run, heures, connexions)?;
    if p.mers.is_empty() {
        eprintln!("aucun run de vagues publié : mer calme");
    }
    resumer(&p);
    let octets = p.encode(|b| zstd::encode_all(b, 19).unwrap_or_default());
    Prevision::decode(&octets).ctx("relecture de meteo.bin")?;
    fs::create_dir_all(sortie).ctx(sortie.display())?;
    let tmp = sortie.join(".meteo.bin.partiel");
    fs::write(&tmp, &octets).ctx(tmp.display())?;
    fs::rename(&tmp, &chemin).ctx(chemin.display())?;
    Ok((run, true))
}

/// Résumé dans le journal : quelques villes à l'heure du run et une heure après.
fn resumer(p: &Prevision) {
    for (nom, lat, lon) in [
        ("Brest", 48.39, -4.49),
        ("Paris", 48.86, 2.35),
        ("Marseille", 43.30, 5.37),
        ("Fort-de-France", 14.6, -61.07),
        ("Saint-Denis", -20.88, 55.45),
    ] {
        for h in [0, 1] {
            if let Some(m) = p.au_point(Geo { lat, lon }, p.run + h * HEURE_MS) {
                let [u, v] = m.vent_ms();
                println!(
                    "{nom} +{h} h : {} °C, {} %, nuages {} %, vent {:.1} m/s vers {:.0}°, rafales {:.1}, pluie {:.1} mm/h, neige {:.1}, visibilité {:.0} m, étages {:?} %, plafond {:?} m, vagues {:.1} m",
                    m.temperature,
                    m.humidite,
                    m.nuages,
                    u.hypot(v),
                    u.atan2(v).to_degrees().rem_euclid(360.0),
                    m.rafales_ms(),
                    m.pluie_mmh(),
                    m.neige_mmh(),
                    m.visibilite(),
                    m.etages,
                    m.plafond_m(),
                    m.vagues_m()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heures_iso() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_040_000_000), "2026-11-30T12:00:00Z");
        assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn url_des_fichiers() {
        assert_eq!(
            ARPEGE.url(1_796_018_400_000, "SP1", "000H024H"),
            "https://meteofrance-pnt.s3.rbx.io.cloud.ovh.net/pnt/2026-11-30T06:00:00Z/arpege/025/SP1/arpege__025__SP1__000H024H__2026-11-30T06:00:00Z.grib2"
        );
        assert_eq!(
            arome::AROME.url(1_796_018_400_000, "HP2", "43H48H"),
            "https://meteofrance-pnt.s3.rbx.io.cloud.ovh.net/pnt/2026-11-30T06:00:00Z/arome/0025/HP2/arome__0025__HP2__43H48H__2026-11-30T06:00:00Z.grib2"
        );
        // Les fichiers se suivent, sans trou, jusqu'à la dernière échéance.
        for m in [ARPEGE, arome::AROME] {
            let mut attendue = 0;
            for (plage, premiere, derniere) in m.fichiers {
                assert_eq!(*premiere, attendue, "{plage}");
                attendue = derniere + 1;
            }
            assert_eq!(attendue as usize, ECHEANCES, "{}", m.nom);
        }
    }

    #[test]
    fn le_run_a_prendre() {
        let h = |n: i64| 1_796_018_400_000 + n * HEURE_MS;
        // Derniers runs publiés par ARPEGE et par AROME, en heures ; il est 13 h après le premier.
        let choix = |arpege: &'static [i64], arome: &'static [i64]| {
            choisir(h(13), |m, run| Ok(if m.nom == "arpege" { arpege } else { arome }.iter().any(|&n| h(n) == run)))
        };
        assert_eq!(choix(&[0, 6, 12], &[0, 6, 12]).unwrap(), (h(12), true));
        assert_eq!(choix(&[0, 6, 12], &[0, 6]).unwrap(), (h(6), true), "AROME paraît après : on l'attend");
        assert_eq!(choix(&[0, 6, 12], &[0]).unwrap(), (h(12), false), "deux runs de retard : ARPEGE seul");
        assert_eq!(choix(&[-30], &[-30]).unwrap(), (h(-30), true), "le dernier, même d'hier");
        assert!(choix(&[], &[12]).is_err());

        let mut p = Prevision::new(h(6), 1, 1, GRILLES.to_vec()).unwrap();
        assert!(vaut_encore(&p, h(6), false) && !vaut_encore(&p, h(6), true), "AROME est arrivé depuis");
        assert!(vaut_encore(&p, h(0), true) && !vaut_encore(&p, h(12), false));
        p.grilles[0] = arome::METROPOLE;
        assert!(vaut_encore(&p, h(6), true));
    }

    #[test]
    fn grilles_dans_le_format() {
        assert!(Prevision::new(0, 1, ECHEANCES, GRILLES.to_vec()).is_some());
        // Chaque territoire au milieu de sa grille : Paris, Fort-de-France, Cayenne,
        // Saint-Denis, Mamoudzou, Saint-Pierre.
        let villes = [(48.86, 2.35), (14.6, -61.07), (4.93, -52.33), (-20.88, 55.45), (-12.78, 45.23), (46.78, -56.17)];
        for (g, (lat, lon)) in GRILLES.iter().zip(villes) {
            let (s, o) = (f64::from(g.sud) / 1000.0, f64::from(g.ouest) / 1000.0);
            let p = f64::from(g.pas) / 1000.0;
            assert!(lat > s + p && lat < s + p * f64::from(g.lignes - 2), "{lat}");
            assert!(lon > o + p && lon < o + p * f64::from(g.colonnes - 2), "{lon}");
        }
        assert_eq!(grille_de(0), (0, 0));
        assert_eq!(grille_de(GRILLES[0].points()), (1, 0));
    }

    #[test]
    fn plafond_du_ciel() {
        let ciel = |f: fn(f32) -> f32| plafond(HAUTEURS.map(|h| f(h as f32)));
        assert_eq!(ciel(|_| 0.0), f32::INFINITY);
        assert_eq!(ciel(|_| 49.0), f32::INFINITY, "quelques nuages");
        assert_eq!(ciel(|_| 100.0), 50.0, "brouillard");
        assert_eq!(ciel(|h| if h >= 1000.0 { 100.0 } else { 0.0 }), 812.5, "à mi-chemin de 625 et 1 000 m");
        // La couche la plus basse qui bouche le ciel, pas la première venue.
        assert_eq!(
            ciel(|h| if h == 100.0 {
                30.0
            } else if h >= 2000.0 {
                80.0
            } else {
                0.0
            }),
            1812.5
        );
    }

    /// Tous les champs de `modele` pour une prévision de `heures` h, en `points` points : chacun y vaut `valeur(quoi,
    /// échéance)`.
    pub(super) fn recus(
        modele: &Modele,
        points: usize,
        heures: u32,
        valeur: impl Fn(Quoi, u32) -> f32,
    ) -> Vec<Recu<Quoi>> {
        let mut v = Vec::new();
        for (quoi, pas) in modele.paquets.iter().flat_map(|p| p.champs.iter().map(|(q, _)| (*q, p.pas))) {
            let cumul = matches!(quoi, Quoi::Precipitations | Quoi::Neige | Quoi::Rafales);
            for a in (u32::from(cumul)..=heures).filter(|a| a.is_multiple_of(pas)) {
                let de = match quoi {
                    Quoi::Precipitations | Quoi::Neige => 0,
                    Quoi::Rafales => a - 1,
                    _ => a,
                };
                v.push(Recu { quoi, de, a, valeurs: vec![valeur(quoi, a); points] });
            }
        }
        v
    }

    /// Tous les champs d'ARPEGE.
    pub(super) fn d_arpege(heures: u32, valeur: impl Fn(Quoi, u32) -> f32) -> Vec<Recu<Quoi>> {
        recus(&ARPEGE, GRILLES.iter().map(Grille::points).sum(), heures, valeur)
    }

    #[test]
    fn des_champs_a_la_prevision() {
        let valeur = |q: Quoi, e: u32| match q {
            Quoi::Vent(k) => [3.0, -4.0][usize::from(k)],
            Quoi::Rafales => e as f32,
            Quoi::Temperature => 273.15 + e as f32,
            Quoi::Humidite => 80.0,
            // La nébulosité totale en fraction, celle des étages en pourcentage, celle des hauteurs en fraction.
            Quoi::Nuages => 0.75,
            Quoi::Etage(k) => f32::from(k) * 30.0,
            Quoi::AHauteur(k) => f32::from(u8::from(k >= 4)),
            Quoi::Precipitations => 2.0 * e as f32,
            Quoi::Neige => 0.5 * e as f32,
            Quoi::VentEtage(k, i) => f32::from(k) * 10.0 + f32::from(i) + 4.0 * e as f32,
        };
        let p = assembler(0, 6, d_arpege(5, valeur)).unwrap();
        let g = GRILLES[0].geo(3, 4);
        let m = |h: i64| p.au_point(g, h * HEURE_MS).unwrap();
        // Rafales : au moins le vent moyen, et la première heure pour l'échéance 0.
        assert_eq!([m(0).rafales_ms(), m(5).rafales_ms()], [5.0, 5.0]);
        assert_eq!((m(0).pluie_mmh(), m(0).neige_mmh(), m(5).pluie_mmh()), (1.5, 0.5, 1.5));
        assert_eq!((m(4).temperature, m(4).humidite, m(4).nuages, m(4).etages), (4, 80, 75, [0, 30, 60]));
        // 500 m, à mi-chemin de 375 et 625 m.
        assert_eq!(m(2).plafond_m(), Some(500.0));
        // Le vent en altitude, entre deux échéances de trois heures ; après la dernière, elle tient.
        assert_eq!([m(0).vents[1], m(2).vents[1], m(5).vents[1]], [[10, 11], [18, 19], [22, 23]]);
        // Un champ qui manque, un intervalle inattendu : refusés, et dits.
        let mut sans = d_arpege(5, valeur);
        sans.retain(|r| (r.quoi, r.a) != (Quoi::Etage(1), 3));
        assert_eq!(assembler(0, 6, sans).unwrap_err().to_string(), "Etage(1) manque à l'échéance 3 h");
        let mut faux = d_arpege(5, valeur);
        faux[0].de = 3;
        assert!(assembler(0, 6, faux).is_err());
    }
}
