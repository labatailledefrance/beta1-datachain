//! `chaine meteo` : prévisions réelles de Météo-France → `meteo.bin` (A-11).
//!
//! Source : modèle global **ARPEGE** au quart de degré, paquet de surface
//! `SP1`, publié en données ouvertes sans jeton (Licence Ouverte 2.0) sur le
//! stockage objet de Météo-France (`meteofrance-pnt`). Quatre runs par jour
//! (0, 6, 12 et 18 h UTC), échéances horaires ; on prend les 48 premières
//! heures (deux fichiers de 270 Mo environ).
//!
//! On ne télécharge pas les fichiers entiers : on lit l'en-tête de chaque
//! message par plage HTTP, puis seulement les messages des paramètres utiles
//! (environ 280 Mo par run, le globe entier ; les messages GRIB ne se
//! découpent pas). Le résultat garde une grille par territoire du jeu.
//!
//! Lancé par le CronJob `meteo` du chart `game`, toutes les heures : rien
//! n'est écrit si `meteo.bin` porte déjà le dernier run publié.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use beta1_common::meteo::{Grille, Mesure, Prevision};
use ureq::Agent;

use crate::erreur::{Contexte, Erreur, Res};
use crate::grib::{self, Champ, Parametre};
use crate::telechargement::AGENT_HTTP;

/// Stockage objet des prévisions de Météo-France.
pub const BASE: &str = "https://meteofrance-pnt.s3.rbx.io.cloud.ovh.net/pnt";
/// Fichiers du paquet SP1 d'ARPEGE 0,25° : (plage d'échéances, première, dernière).
const FICHIERS: [(&str, u32, u32); 2] = [("000H024H", 0, 24), ("025H048H", 25, 48)];
/// Échéances gardées : 0 à 48 h.
pub const ECHEANCES: usize = 49;
const HEURE_MS: i64 = 3_600_000;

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

/// Paramètres lus (tables WMO 4.2, niveau : 103 = hauteur au-dessus du sol, 1 = surface).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Champ_ {
    VentU,
    VentV,
    Rafales,
    Temperature,
    Humidite,
    Nuages,
    Precipitations,
    Neige,
}

const PARAMETRES: [(Champ_, Parametre); 8] = [
    (Champ_::VentU, Parametre { discipline: 0, categorie: 2, numero: 2, niveau: 103, hauteur: 10 }),
    (Champ_::VentV, Parametre { discipline: 0, categorie: 2, numero: 3, niveau: 103, hauteur: 10 }),
    (Champ_::Rafales, Parametre { discipline: 0, categorie: 2, numero: 22, niveau: 103, hauteur: 10 }),
    (Champ_::Temperature, Parametre { discipline: 0, categorie: 0, numero: 0, niveau: 103, hauteur: 2 }),
    (Champ_::Humidite, Parametre { discipline: 0, categorie: 1, numero: 1, niveau: 103, hauteur: 2 }),
    (Champ_::Nuages, Parametre { discipline: 0, categorie: 6, numero: 1, niveau: 1, hauteur: 0 }),
    (Champ_::Precipitations, Parametre { discipline: 0, categorie: 1, numero: 52, niveau: 1, hauteur: 0 }),
    (Champ_::Neige, Parametre { discipline: 0, categorie: 1, numero: 66, niveau: 1, hauteur: 0 }),
];

/// Un message à télécharger : champ, intervalle (heures depuis le run ; début =
/// fin pour un instantané), début et longueur dans le fichier.
#[derive(Clone, Debug)]
struct Message {
    url: String,
    champ: Champ_,
    de: u32,
    a: u32,
    debut: u64,
    longueur: u64,
}

fn agent() -> Agent {
    Agent::config_builder()
        .user_agent(AGENT_HTTP)
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .into()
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

fn url(run: i64, plage: &str) -> String {
    let r = iso(run);
    format!("{BASE}/{r}/arpege/025/SP1/arpege__025__SP1__{plage}__{r}.grib2")
}

/// Taille d'un fichier publié, ou `None` s'il n'existe pas (encore).
fn taille(agent: &Agent, u: &str) -> Res<Option<u64>> {
    let r = agent.head(u).call().ctx(u)?;
    match r.status().as_u16() {
        200 => Ok(r.headers().get("content-length").and_then(|v| v.to_str().ok()?.parse().ok())),
        403 | 404 => Ok(None),
        c => Err(Erreur(format!("{u} : statut HTTP {c}"))),
    }
}

/// Octets `[debut, debut + n)` d'un fichier.
fn plage(agent: &Agent, u: &str, debut: u64, n: u64) -> Res<Vec<u8>> {
    let mut essai = 0;
    loop {
        essai += 1;
        let r = agent.get(u).header("Range", format!("bytes={debut}-{}", debut + n - 1)).call();
        let res: Res<Vec<u8>> = (|| {
            let mut r = r.ctx(u)?;
            if r.status().as_u16() != 206 {
                return Err(Erreur(format!("{u} : statut HTTP {} pour une plage", r.status().as_u16())));
            }
            let mut b = Vec::with_capacity(n as usize);
            r.body_mut().as_reader().take(n).read_to_end(&mut b).ctx(u)?;
            if b.len() as u64 != n {
                return Err(Erreur(format!("{u} : plage tronquée ({} octets sur {n})", b.len())));
            }
            Ok(b)
        })();
        match res {
            Ok(b) => return Ok(b),
            Err(e) if essai >= 4 => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_secs(2 << essai)),
        }
    }
}

/// Dernier run dont les deux fichiers sont publiés, parmi ceux des deux derniers jours.
fn dernier_run(agent: &Agent, maintenant: i64) -> Res<i64> {
    let six = 6 * HEURE_MS;
    let mut run = maintenant.div_euclid(six) * six;
    for _ in 0..8 {
        if taille(agent, &url(run, FICHIERS[1].0))?.is_some() && taille(agent, &url(run, FICHIERS[0].0))?.is_some() {
            return Ok(run);
        }
        run -= six;
    }
    Err("aucun run ARPEGE publié depuis deux jours".into())
}

/// Messages utiles d'un fichier : en-têtes lus un à un par plages.
fn index(agent: &Agent, u: &str, total: u64) -> Res<Vec<Message>> {
    let mut v = Vec::new();
    let mut p = 0u64;
    while p < total {
        let n = (grib::ENTETE as u64).min(total - p);
        let e = grib::entete(&plage(agent, u, p, n)?).ctx(format!("{u} à l'octet {p}"))?;
        if e.longueur == 0 || p + e.longueur > total {
            return Err(Erreur(format!("{u} : message de longueur {} à l'octet {p}", e.longueur)));
        }
        if let Some((c, _)) = PARAMETRES.iter().find(|(_, q)| *q == e.parametre) {
            v.push(Message { url: u.to_owned(), champ: *c, de: e.debut, a: e.fin, debut: p, longueur: e.longueur });
        }
        p += e.longueur;
    }
    Ok(v)
}

/// Valeurs des grilles du jeu, prélevées dans un champ global (point le plus proche).
fn prelever(c: &Champ) -> Res<Vec<f32>> {
    let mut v = Vec::new();
    for g in &GRILLES {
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

/// Champ reçu : paramètre, intervalle (heures), valeurs des grilles.
type Recu = (Champ_, u32, u32, Vec<f32>);

/// Télécharge et décode les messages, `connexions` à la fois.
fn recevoir(agent: &Agent, messages: &[Message], connexions: usize) -> Res<Vec<Recu>> {
    let file = Mutex::new(messages.iter());
    let sortie = Mutex::new(Vec::with_capacity(messages.len()));
    let erreur: Mutex<Option<Erreur>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..connexions.max(1) {
            s.spawn(|| {
                loop {
                    let Some(m) = file.lock().ok().and_then(|mut f| f.next()) else { return };
                    if erreur.lock().map(|e| e.is_some()).unwrap_or(true) {
                        return;
                    }
                    let r = plage(agent, &m.url, m.debut, m.longueur)
                        .and_then(|b| grib::decoder(&b))
                        .and_then(|c| prelever(&c))
                        .map_err(|e| Erreur(format!("{:?} de {} à {} h : {e}", m.champ, m.de, m.a)));
                    match r {
                        Ok(v) => {
                            if let Ok(mut s) = sortie.lock() {
                                s.push((m.champ, m.de, m.a, v));
                            }
                        }
                        Err(e) => {
                            if let Ok(mut x) = erreur.lock() {
                                x.get_or_insert(e);
                            }
                            return;
                        }
                    }
                }
            });
        }
    });
    if let Some(e) = erreur.into_inner().ok().flatten() {
        return Err(e);
    }
    sortie.into_inner().map_err(|_| Erreur("verrou empoisonné".into()))
}

/// Construit la prévision de `echeances` échéances depuis les champs reçus.
///
/// Instantanés (vent, température, humidité, nébulosité) : à leur échéance.
/// Rafales : maximum sur l'heure qui précède l'échéance. Pluie et neige :
/// cumuls depuis le début du run, différenciés d'une heure à l'autre (mm/h).
/// L'échéance 0 reprend les rafales et les précipitations de la première heure.
fn assembler(run: i64, echeances: usize, champs: &[Recu]) -> Res<Prevision> {
    let mut p = Prevision::new(run, HEURE_MS as u32, echeances, GRILLES.to_vec()).ctx("grilles")?;
    let points: usize = GRILLES.iter().map(Grille::points).sum();
    let mut mesures = vec![Mesure::default(); echeances * points];
    // Cumuls depuis le run (pluie, neige) par heure de fin ; cumul nul à l'heure 0.
    let mut cumuls = vec![[None::<&Vec<f32>>; 2]; echeances];
    let zero = vec![0.0f32; points];
    cumuls[0] = [Some(&zero), Some(&zero)];
    let mut vus = vec![[false; 8]; echeances];
    for (c, de, a, v) in champs {
        let e = *a as usize;
        if e >= echeances || v.len() != points {
            continue;
        }
        match c {
            Champ_::Precipitations | Champ_::Neige => {
                if *de != 0 {
                    return Err(Erreur(format!("{c:?} : cumul de {de} à {a} h, attendu depuis le run")));
                }
                cumuls[e][usize::from(*c == Champ_::Neige)] = Some(v);
                continue;
            }
            Champ_::Rafales if *de + 1 != *a => {
                return Err(Erreur(format!("rafales de {de} à {a} h, attendues sur une heure")));
            }
            _ => {}
        }
        vus[e][*c as usize] = true;
        for (k, x) in v.iter().enumerate() {
            let m = &mut mesures[e * points + k];
            match c {
                Champ_::VentU => m.vent[0] = *x,
                Champ_::VentV => m.vent[1] = *x,
                Champ_::Rafales => m.rafales = *x,
                Champ_::Temperature => m.temperature = *x - 273.15,
                Champ_::Humidite => m.humidite = *x,
                Champ_::Nuages => m.nuages = *x,
                Champ_::Precipitations | Champ_::Neige => {}
            }
        }
    }
    for e in 0..echeances {
        let mut manque: Vec<Champ_> =
            [Champ_::VentU, Champ_::VentV, Champ_::Temperature, Champ_::Humidite, Champ_::Nuages]
                .into_iter()
                .filter(|c| !vus[e][*c as usize])
                .collect();
        if e > 0 && !vus[e][Champ_::Rafales as usize] {
            manque.push(Champ_::Rafales);
        }
        if cumuls[e][0].is_none() {
            manque.push(Champ_::Precipitations);
        }
        if cumuls[e][1].is_none() {
            manque.push(Champ_::Neige);
        }
        if !manque.is_empty() {
            return Err(Erreur(format!("{manque:?} manquent à l'échéance {e} h")));
        }
    }
    // Nébulosité en fraction (0 à 1) ou en %, selon les paquets : ramenée en %.
    let nuages_en_fraction = mesures.iter().all(|m| m.nuages <= 1.0 + 1e-3);
    for e in 0..echeances {
        // Heure dont on prend rafales et précipitations : la précédente, la première pour l'échéance 0.
        let h = e.max(1).min(echeances - 1);
        for k in 0..points {
            let mut m = mesures[e * points + k];
            if h != e {
                m.rafales = mesures[h * points + k].rafales;
            }
            let par_heure = |i: usize| match (cumuls[h][i], cumuls[h - 1][i]) {
                (Some(b), Some(a)) => (b[k] - a[k]).max(0.0),
                _ => 0.0,
            };
            let (total, neige) = if h == 0 { (0.0, 0.0) } else { (par_heure(0), par_heure(1)) };
            if nuages_en_fraction {
                m.nuages *= 100.0;
            }
            // Pluie = précipitations moins la neige ; rafales au moins le vent moyen.
            m.pluie = (total - neige).max(0.0);
            m.neige = neige;
            m.rafales = m.rafales.max(m.vent[0].hypot(m.vent[1]));
            let (g, i) = grille_de(k);
            let indice = p.indice(e, g, i);
            p.valeurs[indice] = m.quantifier();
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

/// Run porté par un `meteo.bin` existant.
fn run_existant(chemin: &Path) -> Option<i64> {
    Prevision::decode(&fs::read(chemin).ok()?).ok().map(|p| p.run)
}

/// Écrit `sortie/meteo.bin` depuis le dernier run publié ; rend le run (ms UTC)
/// et dit s'il était nouveau.
/// `heures` : dernière échéance gardée (48 au plus ; moins pour un essai).
pub fn executer(sortie: &Path, connexions: usize, heures: u32) -> Res<(i64, bool)> {
    let heures = heures.clamp(1, ECHEANCES as u32 - 1);
    let agent = agent();
    let maintenant = SystemTime::now().duration_since(UNIX_EPOCH).ctx("horloge")?.as_millis() as i64;
    let run = dernier_run(&agent, maintenant)?;
    let chemin = sortie.join("meteo.bin");
    if run_existant(&chemin) == Some(run) {
        return Ok((run, false));
    }
    let mut messages = Vec::new();
    for (plage_, premiere, derniere) in FICHIERS {
        let u = url(run, plage_);
        let total = taille(&agent, &u)?.ctx(format!("{u} disparu"))?;
        let m = index(&agent, &u, total)?;
        messages.extend(m.into_iter().filter(|m| (premiere..=derniere).contains(&m.a) && m.a <= heures));
        if derniere >= heures {
            break;
        }
    }
    let champs = recevoir(&agent, &messages, connexions)?;
    let p = assembler(run, heures as usize + 1, &champs)?;
    // Résumé dans le journal : quelques villes à l'heure du run et une heure après.
    for (nom, lat, lon) in [
        ("Brest", 48.39, -4.49),
        ("Paris", 48.86, 2.35),
        ("Marseille", 43.30, 5.37),
        ("Fort-de-France", 14.6, -61.07),
        ("Saint-Denis", -20.88, 55.45),
    ] {
        for h in [0, 1] {
            if let Some(m) = p.au_point(beta1_common::geodesie::Geo { lat, lon }, run + h * HEURE_MS) {
                let [u, v] = m.vent_ms();
                println!(
                    "{nom} +{h} h : {} °C, {} %, nuages {} %, vent {:.1} m/s vers {:.0}°, rafales {:.1}, pluie {:.1} mm/h, neige {:.1}, visibilité {:.0} m",
                    m.temperature,
                    m.humidite,
                    m.nuages,
                    u.hypot(v),
                    u.atan2(v).to_degrees().rem_euclid(360.0),
                    m.rafales_ms(),
                    m.pluie_mmh(),
                    m.neige_mmh(),
                    m.visibilite()
                );
            }
        }
    }
    let octets = p.encode(|b| zstd::encode_all(b, 19).unwrap_or_default());
    beta1_common::meteo::Prevision::decode(&octets).ctx("relecture de meteo.bin")?;
    fs::create_dir_all(sortie).ctx(sortie.display())?;
    let tmp = sortie.join(".meteo.bin.partiel");
    fs::write(&tmp, &octets).ctx(tmp.display())?;
    fs::rename(&tmp, &chemin).ctx(chemin.display())?;
    Ok((run, true))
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
            url(1_796_018_400_000, "000H024H"),
            "https://meteofrance-pnt.s3.rbx.io.cloud.ovh.net/pnt/2026-11-30T06:00:00Z/arpege/025/SP1/arpege__025__SP1__000H024H__2026-11-30T06:00:00Z.grib2"
        );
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
}
