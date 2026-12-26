//! Fond de la mer : là où le relief ne le connaît pas (B-01, G-02).
//!
//! L'eau arrête le lidar : dans les ports, les rades et les estuaires, le RGE ALTI donne la **surface** de la
//! mer au passage de l'avion, à plat au centimètre près d'un bord à l'autre d'une dalle. Prise pour le fond,
//! elle faisait découvrir à marée basse les bassins du Havre ou de Saint-Nazaire, que les navires évitaient
//! alors. Ces nœuds-là n'ont pas de donnée, comme la pleine mer.
//!
//! La même surface dit où la BD TOPO a oublié la mer : dans une commune qui s'étend sur un estuaire (devant
//! Saint-Nazaire), une case sans eau mais à plat sous le niveau zéro est de la mer, si rien des terres n'y touche ;
//! entre deux passages de l'avion, il y reste des bandes sans aucun relief, de la mer aussi. Le bord d'une
//! rivière, à plat de même, déborde de quelques mètres du tracé de la BD TOPO : ce n'est pas la mer.
//!
//! L'eau des terres (fleuves, étangs, bassins fermés d'écluses) garde son relief : c'est sa surface, que le
//! client dessine.
//!
//! Deux tiles voisines doivent ôter les mêmes nœuds de leur bord commun, même d'un département à l'autre. Tout
//! ne dépend donc que de la position du nœud : un **carré** uni autour de lui, et non l'aire d'un plan coupé au
//! bord de la tile, et l'occupation des cases qui le touchent, prise une case au-delà du bord.

use crate::relief::{Noeuds, SANS};

/// Côté (m, donc nœuds) du plus petit carré uni qui est une surface d'eau, hors des communes : le lidar ne rend
/// jamais autant de points de même altitude au centimètre sur une vase.
const CARRE: usize = 21;
/// Le même, dans une commune sans eau d'après la BD TOPO : le fond d'une forme de radoub n'est pas un estuaire.
const CARRE_A_TERRE: usize = 61;
/// Part d'un tel carré dont il faut connaître l'altitude : un nœud sur quatre. Devant Saint-Nazaire, la bande sans
/// relief a 36 m de large.
const CONNUS: usize = 4;
/// Nœuds de 1 m par côté de tile.
const N: usize = 1001;
/// Nœuds au-delà de chaque bord de la tile dont dépend ce qu'on y ôte.
const BORD: usize = CARRE_A_TERRE - 1;
/// Côté (nœuds) de la tile et de son [`BORD`].
const L: usize = N + 2 * BORD;
/// Cases de 2 m au-delà de chaque bord de la tile : celles que touche le [`BORD`].
pub const AUTOUR: usize = BORD / 2 + 1;
/// Cases de 2 m par côté de tile, [`AUTOUR`] compris.
pub const COTE: usize = 500 + 2 * AUTOUR;

/// Départements qui ont de la mer, ou une commune sur un estuaire : les seuls dont la sortie change.
const LITTORAUX: [&str; 34] = [
    "D006", "D011", "D013", "D014", "D017", "D022", "D027", "D029", "D02A", "D02B", "D030", "D033", "D034", "D035",
    "D040", "D044", "D050", "D056", "D059", "D062", "D064", "D066", "D076", "D080", "D083", "D085", "D971", "D972",
    "D973", "D974", "D975", "D976", "D977", "D978",
];

/// Le département `zone` (`D029`) touche la mer.
pub fn littoral(zone: &str) -> bool {
    LITTORAUX.contains(&zone)
}

/// Ce qu'est une case pour le fond de la mer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Case {
    /// Hors des communes.
    Mer,
    /// Dans une commune, sans eau d'après la BD TOPO.
    Terre,
    /// Fleuve, étang ou bassin d'une commune.
    Eau,
}

/// Altitude d'un nœud dont aucun carré uni ne veut.
const INTERDIT: i32 = i32::MAX;

/// Nœuds de la tile (1 001 × 1 001) que contient un carré de `carre` m, au niveau zéro ou en dessous, dont les
/// nœuds connus, `connus` au moins, ont tous la même altitude. `z` : altitude (cm) de chaque nœud de la tile et de
/// son [`BORD`], [`SANS`] ou [`INTERDIT`].
fn a_plat(z: &[i32], carre: usize, connus: usize) -> Vec<bool> {
    let mut hauts = z.to_vec();
    extremes(&mut hauts, carre, i32::max);
    let mut bas: Vec<i32> = z.iter().map(|&a| if a == SANS { INTERDIT } else { a }).collect();
    extremes(&mut bas, carre, i32::min);
    // Nœuds connus au sud-ouest de chacun, une ligne et une colonne de zéros en plus.
    let mut sommes = vec![0u32; (L + 1) * (L + 1)];
    for j in 0..L {
        let mut ligne = 0;
        for i in 0..L {
            ligne += u32::from(z[j * L + i] != SANS);
            sommes[(j + 1) * (L + 1) + i + 1] = sommes[j * (L + 1) + i + 1] + ligne;
        }
    }
    let somme = |i: usize, j: usize| sommes[j * (L + 1) + i];
    let uni = |i: usize, j: usize| {
        let k = j * L + i;
        let (e, n) = (i + carre, j + carre);
        e <= L
            && n <= L
            && hauts[k] <= 0
            && hauts[k] == bas[k]
            && (somme(e, n) + somme(i, j) - somme(e, j) - somme(i, n)) as usize >= connus
    };
    let mut dedans = vec![false; N * N];
    // Chaque coin sud-ouest étend son carré vers l'est, puis vers le nord.
    let mut colonnes = vec![0usize; L];
    for j in 0..L {
        let mut ligne = 0usize;
        for (i, colonne) in colonnes.iter_mut().enumerate() {
            ligne = if uni(i, j) { carre } else { ligne.saturating_sub(1) };
            *colonne = if ligne > 0 { carre } else { colonne.saturating_sub(1) };
            let (a, b) = (i.wrapping_sub(BORD), j.wrapping_sub(BORD));
            if a < N && b < N {
                dedans[b * N + a] = *colonne > 0;
            }
        }
    }
    dedans
}

/// Remplace chaque valeur d'une grille de [`L`] × [`L`] par l'extrême `f` (le plus petit, le plus grand) du carré
/// de côté `carre` dont elle est le coin sud-ouest : des carrés deux fois plus grands à chaque passe.
fn extremes(v: &mut [i32], carre: usize, f: fn(i32, i32) -> i32) {
    let mut passe = |d: usize| {
        for ligne in v.as_chunks_mut::<L>().0 {
            for i in 0..L - d {
                ligne[i] = f(ligne[i], ligne[i + d]);
            }
        }
        for k in 0..L * (L - d) {
            v[k] = f(v[k], v[k + d * L]);
        }
    };
    let mut cote = 1;
    while 2 * cote <= carre {
        passe(cote);
        cote *= 2;
    }
    passe(carre - cote);
}

/// Ôte de la tile `g` (1 m) la surface de la mer : ses nœuds à plat hors des communes, et ceux d'un grand carré
/// uni d'une commune qui n'a aucune eau. `sol` : son relief et une `marge` d'au moins [`BORD`] nœuds ; `cases` :
/// [`COTE`] × [`COTE`] cases de 2 m. Rend les cases de terre dont les quatre coins sont dans un tel carré, par
/// indice croissant : la mer que la BD TOPO ne connaît pas.
pub fn oter(g: &mut Noeuds, sol: &[i32], marge: usize, cases: &[Case]) -> Vec<u32> {
    let (n, o) = (N + 2 * marge, marge - BORD);
    let sol: Vec<i32> = (0..L * L).map(|k| sol[(k / L + o) * n + k % L + o]).collect();
    // Cases que touche le nœud de rang `i` : deux s'il est sur leur bord, sinon une.
    let touchees = |i: usize| i.div_ceil(2)..=i / 2 + 1;
    let case = |a: usize, b: usize| cases[b * COTE + a];
    let touche = |i: usize, j: usize, c: Case| touchees(j).any(|b| touchees(i).any(|a| case(a, b) == c));
    let dans_l_eau = |i: usize, j: usize| touchees(j).all(|b| touchees(i).all(|a| case(a, b) == Case::Eau));
    let large = a_plat(&sol, CARRE, CARRE * CARRE);
    // Le bord d'une eau des terres est à elle : il n'interdit rien à la mer qui la touche.
    let sec = |k: usize| match (k % L, k / L) {
        (i, j) if dans_l_eau(i, j) => INTERDIT,
        (i, j) if touche(i, j, Case::Eau) => SANS,
        _ => sol[k],
    };
    let sec: Vec<i32> = (0..L * L).map(sec).collect();
    let oublie = a_plat(&sec, CARRE_A_TERRE, CARRE_A_TERRE * CARRE_A_TERRE / CONNUS);
    for j in 0..N {
        for i in 0..N {
            let (k, a, b) = (j * N + i, i + BORD, j + BORD);
            if (oublie[k] || large[k] && !touche(a, b, Case::Terre)) && !touche(a, b, Case::Eau) {
                g.cm[k] = SANS;
            }
        }
    }
    let oubliee = |k: &u32| {
        let (a, b) = (*k as usize % 500, *k as usize / 500);
        case(a + AUTOUR, b + AUTOUR) == Case::Terre
            && [(0, 0), (2, 0), (0, 2), (2, 2)].into_iter().all(|(di, dj)| oublie[(2 * b + dj) * N + 2 * a + di])
    };
    (0..250_000).filter(oubliee).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARGE: usize = 70;
    const NF: usize = N + 2 * MARGE;

    /// Relief d'essai : `z` donne l'altitude (cm) au nœud (x, y) de la tile, marge comprise.
    fn grille(z: impl Fn(i32, i32) -> i32) -> Vec<i32> {
        let m = MARGE as i32;
        (0..NF * NF).map(|k| z((k % NF) as i32 - m, (k / NF) as i32 - m)).collect()
    }

    /// Un fond de vase, jamais uni.
    fn vase(x: i32, y: i32) -> i32 {
        -50 - (x * 7 + y * 13).rem_euclid(5)
    }

    /// Nœuds à plat d'un relief d'essai.
    fn plats(g: &[i32]) -> Vec<bool> {
        let o = MARGE - BORD;
        let z: Vec<i32> = (0..L * L).map(|k| g[(k / L + o) * NF + k % L + o]).collect();
        a_plat(&z, CARRE, CARRE * CARRE)
    }

    /// Cases d'essai : `c` donne celle de rang (a, b) de la tile.
    fn cases(c: impl Fn(i32, i32) -> Case) -> Vec<Case> {
        let m = AUTOUR as i32;
        (0..COTE * COTE).map(|k| c((k % COTE) as i32 - m, (k / COTE) as i32 - m)).collect()
    }

    #[test]
    fn une_surface_est_unie_large_et_basse() {
        // Un bassin de 60 m, un chenal de 15 m, un bassin à flot derrière son écluse.
        let g = grille(|x, y| match (x, y) {
            (100..160, 100..160) => -277,
            (300..315, 0..1000) => -277,
            (500..600, 500..600) => 310,
            _ => vase(x, y),
        });
        let p = plats(&g);
        let vus = |x: usize, y: usize| p[y * N + x];
        assert_eq!(
            [vus(100, 100), vus(159, 159), vus(130, 101), vus(160, 130), vus(99, 130)],
            [true, true, true, false, false]
        );
        assert_eq!(p.iter().filter(|x| **x).count(), 60 * 60, "ni le chenal, ni l'eau retenue, ni la vase");
    }

    #[test]
    fn un_quai_en_biais_ne_laisse_pas_de_frange() {
        let p = plats(&grille(|x, y| if x + y < 900 { -279 } else { 473 }));
        assert!((0..N * N).all(|k| p[k] == (k % N + k / N < 900)));
    }

    /// Une dalle, un niveau : la tile de l'est et celle de l'ouest ôtent les mêmes nœuds de leur bord commun, une
    /// rivière proche comprise.
    #[test]
    fn deux_tiles_ont_le_meme_bord() {
        let monde = |x: i32, y: i32| match (x, y) {
            (_, 700..) => vase(x, y),
            (..990, _) => -180,
            (990..995, _) => vase(x, y),
            _ => -110,
        };
        let sol = |a: i32, b: i32| if a >= 520 && b < 100 { Case::Eau } else { Case::Terre };
        let otes = |est: i32| {
            let mut g = Noeuds::new(1);
            g.cm.fill(0);
            oter(&mut g, &grille(|x, y| monde(x + 1000 * est, y)), MARGE, &cases(|a, b| sol(a + 500 * est, b)));
            g
        };
        let (ouest, est) = (otes(0), otes(1));
        let bord: Vec<bool> = (0..N).map(|j| ouest.cm[j * N + 1000] == SANS).collect();
        assert_eq!(bord, (0..N).map(|j| est.cm[j * N] == SANS).collect::<Vec<_>>());
        // Au sud, entre la vase et la rivière, pas la place d'un carré : le bord garde son relief.
        assert_eq!(bord.iter().filter(|x| **x).count(), 700 - 200);
    }

    /// Relief d'une tile à plat partout, une fois la mer ôtée, et ses cases de mer oubliée.
    fn a_plat_partout(c: impl Fn(i32, i32) -> Case) -> (Noeuds, Vec<u32>) {
        let mut g = Noeuds::new(1);
        g.cm.fill(-110);
        let oubliees = oter(&mut g, &grille(|_, _| -110), MARGE, &cases(c));
        (g, oubliees)
    }

    #[test]
    fn l_eau_des_terres_garde_son_relief() {
        // À l'ouest la mer, au milieu une commune sans eau, à l'est un fleuve.
        let (g, oubliees) = a_plat_partout(|a, _| match a {
            ..200 => Case::Mer,
            200..300 => Case::Terre,
            _ => Case::Eau,
        });
        // Le bord ouest du fleuve garde sa surface.
        let connus: Vec<usize> = (0..N).filter(|&i| g.cm[5 * N + i] != SANS).collect();
        assert_eq!((connus[0], connus.len()), (600, 401));
        assert_eq!(oubliees.len(), 100 * 500, "jusqu'au fleuve : rien ne l'en sépare");
        assert_eq!((oubliees[0], oubliees[99], oubliees[100]), (200, 299, 700));
        assert!(littoral("D044") && !littoral("D075"));
    }

    #[test]
    fn une_bande_sans_relief_ne_coupe_pas_l_estuaire() {
        // Deux passages de l'avion : la mer à -1,10 m, 36 m sans relief, puis le fleuve à 0,10 m.
        let mut g = Noeuds::new(1);
        g.cm.fill(0);
        let sol = grille(|x, _| match x {
            ..564 => -110,
            564..600 => SANS,
            _ => 10,
        });
        let c = cases(|a, _| if a < 300 { Case::Terre } else { Case::Eau });
        assert_eq!(oter(&mut g, &sol, MARGE, &c).len(), 300 * 500);
        // Une colline sans relief à côté d'une vase : de la terre.
        let sol = grille(|x, y| if x < 564 { vase(x, y) } else { SANS });
        assert_eq!(oter(&mut g, &sol, MARGE, &c), Vec::<u32>::new());
    }

    #[test]
    fn le_bord_d_une_riviere_n_est_pas_la_mer() {
        // La rivière de la BD TOPO, et 40 m d'eau à plat qu'elle ne connaît pas, jusqu'au quai.
        let mut g = Noeuds::new(1);
        g.cm.fill(0);
        let sol = grille(|x, _| if x < 640 { -280 } else { 450 });
        let c = cases(|a, _| if a < 300 { Case::Eau } else { Case::Terre });
        assert_eq!(oter(&mut g, &sol, MARGE, &c), Vec::<u32>::new());
        assert!(g.cm.iter().all(|&z| z != SANS));
    }

    #[test]
    fn une_forme_de_radoub_n_est_pas_la_mer() {
        // 50 m de fond plat dans une commune : de la terre ; le même bassin hors des communes, de l'eau.
        let sol = grille(|x, y| if (400..450).contains(&x) && (0..200).contains(&y) { -610 } else { vase(x, y) });
        let mut g = Noeuds::new(1);
        g.cm.fill(0);
        assert_eq!(oter(&mut g, &sol, MARGE, &cases(|_, _| Case::Terre)).len(), 0);
        assert!(g.cm.iter().all(|&z| z != SANS));
        oter(&mut g, &sol, MARGE, &cases(|_, _| Case::Mer));
        assert_eq!(g.cm.iter().filter(|&&z| z == SANS).count(), 50 * 200);
    }
}
