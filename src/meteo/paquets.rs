//! Fichiers GRIB2 publiés par Météo-France : trouver les messages utiles d'un fichier sans le télécharger, puis ne
//! recevoir qu'eux.
//!
//! Un fichier est une suite de messages dont chacun dit sa longueur : on saute de l'un à l'autre en ne lisant que leurs
//! en-têtes. Les plus gros ont des milliers de messages (deux gigaoctets et demi) : ils se lisent par **segments**, en
//! parallèle. Le début d'un segment tombe au milieu d'un message : on y cherche le début du suivant ; la marche d'un
//! segment doit finir exactement là où commence le prochain, sinon le fichier est refusé.
//!
//! Les messages d'un même paramètre se suivent : un segment qui commence et finit dans un paramètre dont on ne veut pas
//! n'est pas lu.

use std::io::Read;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ureq::Agent;

use crate::erreur::{Contexte, Erreur, Res};
use crate::grib::{self, Champ, Parametre};
use crate::telechargement::AGENT_HTTP;

/// Longueur d'un segment (octets).
const SEGMENT: u64 = 128 << 20;
/// Octets lus à la fois pour trouver le début d'un message.
const FENETRE: u64 = 256 << 10;
/// Octets au plus où le chercher : bien plus que le plus long message.
const RECHERCHE: u64 = 16 << 20;

/// Un message à télécharger : ce qu'il porte, son intervalle (heures depuis le run ; début = fin pour un instantané), sa
/// place dans le fichier.
#[derive(Clone, Debug)]
pub(super) struct Message<T> {
    pub url: String,
    pub quoi: T,
    pub de: u32,
    pub a: u32,
    debut: u64,
    longueur: u64,
}

/// Un champ reçu : ce qu'il porte, son intervalle (heures), les valeurs prélevées.
#[derive(Clone, Debug)]
pub(super) struct Recu<T> {
    pub quoi: T,
    pub de: u32,
    pub a: u32,
    pub valeurs: Vec<f32>,
}

pub(super) fn agent() -> Agent {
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

/// Taille d'un fichier publié, ou `None` s'il n'existe pas (encore).
pub(super) fn taille(agent: &Agent, u: &str) -> Res<Option<u64>> {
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

/// `f` appliquée à chaque tâche, `connexions` à la fois ; les résultats dans l'ordre des tâches, ou la première erreur.
pub(super) fn en_parallele<A: Sync, B: Send>(
    taches: &[A],
    connexions: usize,
    f: impl Fn(&A) -> Res<B> + Sync,
) -> Res<Vec<B>> {
    let suivante = AtomicUsize::new(0);
    let sortie = Mutex::new(Vec::with_capacity(taches.len()));
    let erreur: Mutex<Option<Erreur>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..connexions.clamp(1, taches.len().max(1)) {
            s.spawn(|| {
                loop {
                    let k = suivante.fetch_add(1, Ordering::Relaxed);
                    let Some(t) = taches.get(k) else { return };
                    if erreur.lock().map(|e| e.is_some()).unwrap_or(true) {
                        return;
                    }
                    match f(t) {
                        Ok(v) => {
                            if let Ok(mut s) = sortie.lock() {
                                s.push((k, v));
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
    let mut v = sortie.into_inner().map_err(|_| Erreur("verrou empoisonné".into()))?;
    v.sort_unstable_by_key(|(k, _)| *k);
    Ok(v.into_iter().map(|(_, b)| b).collect())
}

/// Où lire un fichier : ses octets `[debut, debut + n)`.
pub(super) type Lire<'a> = dyn Fn(u64, u64) -> Res<Vec<u8>> + Sync + 'a;

/// En-tête du message qui commence à l'octet `p` d'un fichier de `total` octets : sa longueur, et ce qu'il est si notre
/// lecteur le connaît.
fn entete(lire: &Lire, p: u64, total: u64) -> Res<(u64, Option<grib::Entete>)> {
    let b = lire(p, (grib::ENTETE as u64).min(total - p))?;
    let longueur = grib::longueur(&b).ctx(format!("octet {p}"))?;
    if longueur == 0 || p + longueur > total {
        return Err(Erreur(format!("message de longueur {longueur} à l'octet {p}")));
    }
    Ok((longueur, grib::entete(&b).ok()))
}

/// Début du premier message à partir de l'octet `p`, au milieu d'un fichier de `total` octets : la signature, une
/// longueur, et au bout un autre message ou la fin du fichier ; `None` s'il est dans le dernier message.
fn premier(lire: &Lire, p: u64, total: u64) -> Res<Option<u64>> {
    let fin = (p + RECHERCHE).min(total);
    let mut a = p;
    while a < fin {
        // Un peu plus que la fenêtre : une signature à cheval sur deux fenêtres y est entière.
        let b = lire(a, (FENETRE + 16).min(total - a))?;
        for k in b.windows(4).enumerate().filter(|(_, w)| *w == b"GRIB").map(|(k, _)| k) {
            let ici = a + k as u64;
            let Some(l) = b.get(k..).and_then(|x| grib::longueur(x).ok()).filter(|&l| l > 0 && ici + l <= total) else {
                continue;
            };
            if ici + l == total || lire(ici + l, 4.min(total - ici - l))? == b"GRIB" {
                return Ok(Some(ici));
            }
        }
        a += FENETRE;
    }
    if fin == total { Ok(None) } else { Err(Erreur(format!("aucun message à partir de l'octet {p}"))) }
}

/// Même paramètre, au même genre de niveau : leurs messages se suivent dans un fichier.
fn meme_suite(a: &Parametre, b: &Parametre) -> bool {
    (a.discipline, a.categorie, a.numero, a.niveau) == (b.discipline, b.categorie, b.numero, b.niveau)
}

/// Messages voulus d'un fichier de `total` octets, dans leur ordre : ce qu'ils sont, début et longueur.
fn chercher<T: Copy + Sync + Send>(
    lire: &Lire,
    total: u64,
    segment: u64,
    connexions: usize,
    voulus: &[(T, Parametre)],
) -> Res<Vec<(T, grib::Entete, u64)>> {
    let debuts: Vec<u64> = (0..total.div_ceil(segment)).map(|k| k * segment).collect();
    let bornes = en_parallele(&debuts, connexions, |&p| {
        let Some(p) = (if p == 0 { Some(0) } else { premier(lire, p, total)? }) else { return Ok(None) };
        Ok(Some((p, entete(lire, p, total)?.1.map(|e| e.parametre))))
    })?;
    let mut bornes: Vec<(u64, Option<Parametre>)> = bornes.into_iter().flatten().collect();
    // Un segment plus court qu'un message commence là où commence le suivant.
    bornes.dedup_by_key(|(p, _)| *p);
    let segments: Vec<(u64, u64)> = bornes
        .iter()
        .enumerate()
        .filter_map(|(k, (p, ici))| {
            let suivant = bornes.get(k + 1);
            let inutile = suivant
                .and_then(|(_, x)| x.as_ref())
                .zip(ici.as_ref())
                .is_some_and(|(b, a)| meme_suite(a, b) && !voulus.iter().any(|(_, v)| meme_suite(v, a)));
            (!inutile).then(|| (*p, suivant.map_or(total, |(q, _)| *q)))
        })
        .collect();
    let trouves = en_parallele(&segments, connexions, |&(debut, fin)| {
        let (mut v, mut p) = (Vec::new(), debut);
        while p < fin {
            let (longueur, e) = entete(lire, p, total)?;
            if let Some(e) = e
                && let Some((quoi, _)) = voulus.iter().find(|(_, x)| *x == e.parametre)
            {
                v.push((*quoi, e, p));
            }
            p += longueur;
        }
        if p != fin {
            return Err(Erreur(format!("un message déborde sur l'octet {fin}")));
        }
        Ok(v)
    })?;
    Ok(trouves.into_iter().flatten().collect())
}

/// Messages voulus du fichier `u` (paramètre et niveau exacts), de l'échéance `premiere` à `derniere`.
pub(super) fn index<T: Copy + Sync + Send>(
    agent: &Agent,
    u: &str,
    connexions: usize,
    voulus: &[(T, Parametre)],
    [premiere, derniere]: [u32; 2],
) -> Res<Vec<Message<T>>> {
    let total = taille(agent, u)?.ctx(format!("{u} disparu"))?;
    let lire = |p: u64, n: u64| plage(agent, u, p, n);
    let trouves = chercher(&lire, total, SEGMENT, connexions, voulus).ctx(u)?;
    Ok(trouves
        .into_iter()
        .filter(|(_, e, _)| (premiere..=derniere).contains(&e.fin))
        .map(|(quoi, e, debut)| Message { url: u.to_owned(), quoi, de: e.debut, a: e.fin, debut, longueur: e.longueur })
        .collect())
}

/// Télécharge et décode les messages, `connexions` à la fois ; `prelever` n'en garde que les points du jeu.
pub(super) fn recevoir<T: Copy + Sync + Send + std::fmt::Debug>(
    agent: &Agent,
    messages: &[Message<T>],
    connexions: usize,
    prelever: impl Fn(&Message<T>, &Champ) -> Res<Vec<f32>> + Sync,
) -> Res<Vec<Recu<T>>> {
    en_parallele(messages, connexions, |m| {
        plage(agent, &m.url, m.debut, m.longueur)
            .and_then(|b| grib::decoder(&b))
            .and_then(|c| prelever(m, &c))
            .map(|valeurs| Recu { quoi: m.quoi, de: m.de, a: m.a, valeurs })
            .map_err(|e| Erreur(format!("{:?} de {} à {} h : {e}", m.quoi, m.de, m.a)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grib::essai::message;

    /// Un paramètre de vent au niveau `hauteur`.
    fn vent(hauteur: u32) -> Parametre {
        Parametre { discipline: 0, categorie: 2, numero: 2, niveau: 103, hauteur }
    }

    /// Un fichier d'essai : `par_parametre` messages de chacun des paramètres `categories`, au niveau 10, une échéance
    /// chacun.
    fn fichier(categories: &[u8], par_parametre: u32) -> Vec<u8> {
        let mut b = Vec::new();
        for &c in categories {
            for h in 0..par_parametre {
                b.extend(message(Parametre { categorie: c, ..vent(10) }, h, &[0, 1, 2, 20, 40, 60], None));
            }
        }
        b
    }

    /// Cherche dans `b` par segments de `segment` octets ; rend les échéances trouvées et le nombre de lectures.
    fn essai(b: &[u8], segment: u64) -> (Res<Vec<u32>>, usize) {
        let lectures = AtomicUsize::new(0);
        let lire = |p: u64, n: u64| {
            lectures.fetch_add(1, Ordering::Relaxed);
            Ok(b[p as usize..(p + n) as usize].to_vec())
        };
        let r = chercher(&lire, b.len() as u64, segment, 3, &[('v', vent(10))]);
        (r.map(|v| v.iter().map(|(_, e, _)| e.fin).collect()), lectures.into_inner())
    }

    #[test]
    fn les_messages_voulus_par_segments() {
        let b = fichier(&[0, 1, 2, 6], 20);
        let voulus: Vec<u32> = (0..20).collect();
        let entier = essai(&b, u64::MAX);
        assert_eq!(entier.0.unwrap(), voulus);
        assert_eq!(entier.1, 1 + 80, "tous les en-têtes, un à un");
        // Des segments plus courts qu'un message comme d'autres plus longs : les mêmes, dans le même ordre.
        let long = b.len() as u64 / 80;
        for segment in [long / 2, long * 3 + 7, long * 15, b.len() as u64] {
            assert_eq!(essai(&b, segment).0.unwrap(), voulus, "segments de {segment}");
        }
    }

    #[test]
    fn les_parametres_inutiles_ne_se_lisent_pas() {
        let b = fichier(&[0, 2], 100);
        let (trouves, lectures) = essai(&b, b.len() as u64 / 20);
        assert_eq!(trouves.unwrap().len(), 100);
        // La moitié du fichier ne se lit pas : quelques lectures par segment, et les cent messages voulus.
        assert!(lectures < 200, "{lectures}");
    }

    #[test]
    fn un_fichier_abime_est_refuse() {
        let mut b = fichier(&[2], 10);
        let long = b.len() / 10;
        // Une longueur fausse : la marche ne retombe plus sur un message.
        b[3 * long + 15] ^= 1;
        assert!(essai(&b, u64::MAX).0.is_err());
        assert!(essai(b"rien ici", u64::MAX).0.is_err());
    }

    #[test]
    fn les_taches_dans_l_ordre_ou_la_premiere_erreur() {
        let taches: Vec<u32> = (0..50).collect();
        assert_eq!(en_parallele(&taches, 7, |&x| Ok(x * 2)).unwrap(), (0..50).map(|x| x * 2).collect::<Vec<_>>());
        assert_eq!(en_parallele(&[] as &[u32], 4, |&x| Ok(x)).unwrap(), [0; 0]);
        let r = en_parallele(&taches, 3, |&x| if x == 20 { Err(Erreur("vingt".into())) } else { Ok(x) });
        assert_eq!(r.unwrap_err().to_string(), "vingt");
    }
}
