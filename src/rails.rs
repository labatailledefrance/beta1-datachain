//! Réseau ferré national (`rails.bin`, format de [`beta1_common::rails`]) : les voies où roulent les trains, d'une
//! gare à l'autre (D-03).
//!
//! 1. **Lecture et recousure** : les morceaux de voie des tiles publiées, recousus comme les routes ([`graphe`]) ;
//!    ni tramway, ni métro, ni crémaillère.
//! 2. **Élagage** : une voie de service qui ne mène nulle part (heurtoir, embranchement coupé) est retirée, puis
//!    celles que son retrait laisse sans issue.
//! 3. **Réunion** : deux voies de même sorte qui ne se touchent qu'entre elles n'en font qu'une. Restent les
//!    aiguillages, les croisements et les bouts de ligne : le serveur y cherche un trajet en quelques millisecondes.
//!
//! Le résultat ne dépend ni de l'ordre des tiles, ni du nombre de threads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use beta1_common::rails::{NatureVoie, Niveau, Point, Rails, Voie};
use beta1_common::tile::SectionId;
use beta1_common::tile::sections;

use crate::erreur::{Contexte, Res};
use crate::graphe::{self, Fragment, Morceau};
use crate::tuile;

/// Nom du fichier.
pub const FICHIER: &str = "rails.bin";
/// Version du réseau : à monter quand il change sans que les tiles changent (élagage, réunion).
pub const VERSION: u32 = 1;

/// En deçà, une altitude de la BD TOPO (dm) est inconnue : elle y vaut −1000 m.
const INCONNUE: i64 = -5_000;

/// Ce qui distingue deux voies : on ne réunit que celles qui l'ont en commun.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Sorte {
    nature: NatureVoie,
    voies: u8,
    niveau: Niveau,
}

/// Une voie en construction : sa sorte et tous ses points, avec leur altitude (dm) sur un pont.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Troncon {
    points: Vec<Point>,
    altitudes: Vec<i16>,
    sorte: Sorte,
}

impl Troncon {
    fn bouts(&self) -> [Point; 2] {
        [self.points[0], self.points[self.points.len() - 1]]
    }

    /// La même, dans l'autre sens.
    fn retourne(mut self) -> Troncon {
        self.points.reverse();
        self.altitudes.reverse();
        self
    }
}

/// Voies d'une tile.
fn lire_tile(b: &[u8]) -> Res<Vec<Morceau<Sorte>>> {
    let t = tuile::lire(b, true).ctx("tile illisible")?;
    let (cx, cy) = graphe::centre_q(t.header.tile().ctx("zone de la tile")?);
    let Some(s) = t.section(SectionId::Network).ctx("réseau")? else { return Ok(Vec::new()) };
    let voies = sections::network(&s).ctx("réseau")?.railways.into_iter();
    let morceau = |v: sections::Railway| {
        // Les autres natures des tiles (tramway, métro, crémaillère) ne portent pas de train.
        let nature = NatureVoie::depuis(v.nature)?;
        let niveau = match v.level {
            ..0 => Niveau::Tunnel,
            0 => Niveau::Sol,
            1.. => Niveau::Pont,
        };
        let sorte = Sorte { nature, voies: v.tracks, niveau };
        let global = |p: &[f32; 3]| [graphe::global(p[0], cx), graphe::global(p[1], cy), (p[2] * 10.0).round() as i64];
        Some(Morceau { id: v.id, rang: v.rank as u16, attr: sorte, pts: v.points.iter().map(global).collect() })
    };
    Ok(voies.filter_map(morceau).collect())
}

/// Tronçons des fragments recousus, chacun une fois ; sans longueur, il ne mène nulle part. Un pont dont la BD TOPO
/// ignore l'altitude, même par endroits, est au sol, comme le client le dessine.
fn troncons(fragments: Vec<Fragment<Sorte>>) -> Res<BTreeSet<Troncon>> {
    let axe = |v: i64| i32::try_from(v).ctx("coordonnée hors de 32 bits");
    let mut v = BTreeSet::new();
    for mut f in fragments {
        f.pts.dedup_by_key(|p| [p[0], p[1]]);
        if f.pts.len() < 2 {
            continue;
        }
        let points = f.pts.iter().map(|p| Ok([axe(p[0])?, axe(p[1])?])).collect::<Res<Vec<Point>>>()?;
        let mut t = Troncon { points, altitudes: Vec::new(), sorte: f.attr };
        if t.sorte.niveau == Niveau::Pont {
            if f.pts.iter().all(|p| p[2] > INCONNUE) {
                let dm = |p: &[i64; 3]| i16::try_from(p[2]).ctx("altitude hors de 16 bits");
                t.altitudes = f.pts.iter().map(dm).collect::<Res<Vec<i16>>>()?;
            } else {
                t.sorte.niveau = Niveau::Sol;
            }
        }
        v.insert(t);
    }
    Ok(v)
}

/// Bouts de voie en chaque nœud.
fn degres<'a>(v: impl Iterator<Item = &'a Troncon>) -> BTreeMap<Point, usize> {
    let mut d = BTreeMap::new();
    for p in v.flat_map(Troncon::bouts) {
        *d.entry(p).or_default() += 1;
    }
    d
}

/// Retire les voies de service sans issue, jusqu'à ce qu'il n'y en ait plus.
fn elaguer(mut v: BTreeSet<Troncon>) -> BTreeSet<Troncon> {
    loop {
        let (avant, d) = (v.len(), degres(v.iter()));
        v.retain(|t| t.sorte.nature != NatureVoie::Service || t.bouts().iter().all(|p| d[p] > 1));
        if v.len() == avant {
            return v;
        }
    }
}

/// Vrai si une voie qui arrive par les points `a` se prolonge par `b` sans faire demi-tour.
fn dans_l_axe(a: &[Point], b: &[Point]) -> bool {
    let direction = |de: Point, vers: Point| [0, 1].map(|k| i64::from(vers[k]) - i64::from(de[k]));
    let (x, y) = (direction(a[a.len() - 2], a[a.len() - 1]), direction(b[0], b[1]));
    x[0] * y[0] + x[1] * y[1] > 0
}

/// Réunit les voies de même sorte bout à bout, partout où elles ne touchent rien d'autre.
fn reunir(v: BTreeSet<Troncon>) -> Vec<Troncon> {
    let v: Vec<Troncon> = v.into_iter().collect();
    let mut en: BTreeMap<Point, Vec<usize>> = BTreeMap::new();
    for (k, t) in v.iter().enumerate() {
        for p in t.bouts() {
            en.entry(p).or_default().push(k);
        }
    }
    let mut prise = vec![false; v.len()];
    let mut out = Vec::new();
    for k in 0..v.len() {
        if std::mem::replace(&mut prise[k], true) {
            continue;
        }
        // Vers l'avant, puis, retournée, vers l'arrière : retournée deux fois, elle garde le sens de la première.
        let mut t = v[k].clone();
        for _ in 0..2 {
            while let [a, b] = en[&t.bouts()[1]][..] {
                let Some(suivante) = [a, b].into_iter().find(|&x| !prise[x]) else { break };
                let suite = if v[suivante].bouts()[0] == t.bouts()[1] {
                    v[suivante].clone()
                } else {
                    v[suivante].clone().retourne()
                };
                if suite.sorte != t.sorte || !dans_l_axe(&t.points, &suite.points) {
                    break;
                }
                prise[suivante] = true;
                t.points.extend_from_slice(&suite.points[1..]);
                t.altitudes.extend(suite.altitudes.iter().skip(1));
            }
            t = t.retourne();
        }
        out.push(t);
    }
    out
}

/// Le réseau de ces tronçons.
fn reseau(v: Vec<Troncon>) -> Res<Rails> {
    let noeuds: BTreeSet<Point> = v.iter().flat_map(Troncon::bouts).collect();
    let noeuds: Vec<Point> = noeuds.into_iter().collect();
    let rang = |p: Point| noeuds.binary_search(&p).ok().and_then(|k| u32::try_from(k).ok()).ctx("nœud introuvable");
    let mut voies = Vec::with_capacity(v.len());
    for t in v {
        let [de, a] = t.bouts();
        let Sorte { nature, voies: paralleles, niveau } = t.sorte;
        let points = t.points[1..t.points.len() - 1].to_vec();
        voies.push(Voie {
            de: rang(de)?,
            a: rang(a)?,
            nature,
            voies: paralleles,
            niveau,
            points,
            altitudes: t.altitudes,
        });
    }
    Rails::new(noeuds, voies).ctx("réseau ferré incohérent")
}

/// Construit le réseau ferré des départements donnés et l'écrit dans `sortie`. Rend l'empreinte du fichier (16
/// premiers chiffres hexadécimaux du BLAKE3).
pub fn executer(dossiers: &[PathBuf], sortie: &Path) -> Res<String> {
    let mut fragments = Vec::new();
    for d in dossiers {
        let morceaux = graphe::lire_tiles(d, lire_tile)?.into_iter().flatten().collect();
        // Recousu par département, puis en tout.
        fragments.extend(graphe::recoudre(graphe::de_morceaux(morceaux)).0);
    }
    let (fragments, bilan) = graphe::recoudre(fragments);
    let lus = troncons(fragments)?;
    let tous = lus.len();
    let utiles = elaguer(lus);
    let gardes = utiles.len();
    let r = reseau(reunir(utiles))?;
    println!(
        "{tous} tronçons ({} trous), {gardes} après élagage : {} nœuds, {} voies",
        bilan.trous,
        r.noeuds().len(),
        r.voies().len()
    );
    let mut erreur = None;
    let b = r.encode(|c| {
        crate::zst(c, 19).unwrap_or_else(|e| {
            erreur = Some(e);
            Vec::new()
        })
    });
    if let Some(e) = erreur {
        return Err(e);
    }
    // Relu comme le fera le serveur.
    if Rails::decode(&b).ctx("relecture du réseau ferré")? != r {
        return Err("réseau ferré relu différent".into());
    }
    let partiel = sortie.with_extension("partiel");
    std::fs::write(&partiel, &b).ctx(partiel.display())?;
    std::fs::rename(&partiel, sortie).ctx(sortie.display())?;
    Ok(blake3::hash(&b).to_hex()[..16].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use NatureVoie::{Principale, Service};

    fn voie(nature: NatureVoie, points: &[Point]) -> Troncon {
        let sorte = Sorte { nature, voies: 2, niveau: Niveau::Sol };
        Troncon { points: points.to_vec(), altitudes: Vec::new(), sorte }
    }

    #[test]
    fn une_voie_de_service_sans_issue_est_retiree() {
        let ligne = voie(Principale, &[[0, 0], [100, 0]]);
        // Un bout de ligne principale reste ; un évitement aussi ; un faisceau qui finit sur un heurtoir, non.
        let evitement = voie(Service, &[[0, 0], [50, 10], [100, 0]]);
        let faisceau = [voie(Service, &[[100, 0], [150, 5]]), voie(Service, &[[150, 5], [200, 5]])];
        let v: BTreeSet<Troncon> = [ligne.clone(), evitement.clone()].into_iter().chain(faisceau).collect();
        assert_eq!(elaguer(v), BTreeSet::from([ligne, evitement]));
    }

    #[test]
    fn les_voies_bout_a_bout_n_en_font_qu_une() {
        // Quatre tronçons d'une ligne, dont un à l'envers, puis un aiguillage au bout.
        let v = BTreeSet::from([
            voie(Principale, &[[0, 0], [10, 0]]),
            voie(Principale, &[[20, 0], [10, 0]]),
            voie(Principale, &[[20, 0], [25, 1], [30, 0]]),
            voie(Principale, &[[30, 0], [40, 0]]),
            voie(Principale, &[[30, 0], [40, 5]]),
        ]);
        let r = reunir(v);
        assert_eq!(r.len(), 3);
        assert!(r.contains(&voie(Principale, &[[0, 0], [10, 0], [20, 0], [25, 1], [30, 0]])), "{r:?}");
        let r = reseau(r).unwrap();
        assert_eq!(r.noeuds(), [[0, 0], [30, 0], [40, 0], [40, 5]]);
        assert_eq!(r.voies().iter().map(|v| (v.de, v.a)).collect::<Vec<_>>(), [(0, 1), (1, 2), (1, 3)]);
    }

    #[test]
    fn ni_demi_tour_ni_melange() {
        // En tête-bêche, ou de sortes différentes : deux voies.
        let aigu = [voie(Principale, &[[0, 0], [100, 0]]), voie(Principale, &[[100, 0], [10, 9]])];
        assert_eq!(reunir(aigu.into_iter().collect()).len(), 2);
        let droite = voie(Principale, &[[100, 0], [200, 0]]);
        let tunnel = Troncon { sorte: Sorte { niveau: Niveau::Tunnel, ..droite.sorte }, ..droite };
        assert_eq!(reunir(BTreeSet::from([voie(Principale, &[[0, 0], [100, 0]]), tunnel])).len(), 2);
        // Deux morceaux d'un même viaduc gardent l'altitude de chaque point, une fois chacun.
        let pont = |points: &[Point], altitudes: &[i16]| {
            let v = voie(Principale, points);
            let sorte = Sorte { niveau: Niveau::Pont, ..v.sorte };
            Troncon { altitudes: altitudes.to_vec(), sorte, ..v }
        };
        let r =
            reunir(BTreeSet::from([pont(&[[0, 0], [100, 0]], &[500, 510]), pont(&[[200, 0], [100, 0]], &[530, 510])]));
        assert_eq!(r, [pont(&[[0, 0], [100, 0], [200, 0]], &[500, 510, 530])]);
        assert!(reseau(r).is_ok());
        // Une boucle seule se referme une fois.
        let boucle = [
            voie(Principale, &[[0, 0], [50, 80], [150, 80], [200, 0]]),
            voie(Principale, &[[200, 0], [150, -80], [50, -80], [0, 0]]),
        ];
        let r = reunir(boucle.into_iter().collect());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].bouts()[0], r[0].bouts()[1]);
        assert!(reseau(r).is_ok());
    }

    #[test]
    fn un_pont_sans_altitude_est_au_sol() {
        let fragment = |z: i64| Fragment {
            id: 1,
            r0: 0,
            r1: 0,
            attr: Sorte { nature: Principale, voies: 1, niveau: Niveau::Pont },
            pts: vec![[0, 0, 410], [0, 0, 410], [160, 0, z]],
        };
        let un = |z| troncons(vec![fragment(z), fragment(z)]).unwrap().into_iter().collect::<Vec<_>>();
        let connu = un(420);
        assert_eq!((connu.len(), connu[0].points.len()), (1, 2));
        assert_eq!((connu[0].sorte.niveau, &connu[0].altitudes[..]), (Niveau::Pont, &[410, 420][..]));
        let inconnu = un(-10_000);
        assert_eq!((inconnu[0].sorte.niveau, inconnu[0].altitudes.len()), (Niveau::Sol, 0));
    }
}
