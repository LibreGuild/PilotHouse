//! The companion's characters: pixel art drawn here, by hand, for
//! PilotHouse. Each is a grid of sixteen by sixteen squares in two poses,
//! and the colours its letters stand for.
//!
//! These are pictures, as an icon's file is: their colours are the
//! picture's own and do not follow the theme. (At rest the companion is
//! drawn in greys, made from them.)

use gpui_kit::{Hsla, Rgba, rgb};

/// The squares along a side of a character.
pub const SIDE: usize = 16;

/// One character: its two poses, and what each letter is painted with.
pub struct Sprite {
    /// Sixteen rows of sixteen letters each; `.` is nothing.
    pub poses: [[&'static str; SIDE]; 2],
    pub palette: &'static [(char, u32)],
}

impl Sprite {
    /// The colour of square (`x`, `y`) in pose `pose`, if it is painted.
    pub fn square(&self, pose: usize, x: usize, y: usize) -> Option<Rgba> {
        let letter = self.poses[pose % 2][y].as_bytes()[x] as char;
        self.palette
            .iter()
            .find(|(of, _)| *of == letter)
            .map(|(_, color)| rgb(*color))
    }
}

/// `color` as the companion at rest wears it: its lightness alone, faint.
pub fn at_rest(color: Rgba) -> Hsla {
    let light = 0.299 * color.r + 0.587 * color.g + 0.114 * color.b;
    // Greys between a dark and a light one, so the picture keeps its
    // shapes on a dark desktop and on a light one alike.
    Hsla {
        h: 0.,
        s: 0.,
        l: 0.38 + light * 0.34,
        a: 0.7,
    }
}

pub const DOG: Sprite = Sprite {
    poses: [
        [
            "................",
            "................",
            "...BBBBBBBBBB...",
            ".DDBBBBBBBBBBDD.",
            ".DDBBEBBBBEBBDD.",
            ".DDBBEBBBBEBBDD.",
            ".DDBBBWWWWBBBDD.",
            "..DBBWWNNWWBBD..",
            "....BWWWWWWB....",
            "....BBWWWWBB....",
            "....RRRRGRRR....",
            "...BBBBBBBBBB..D",
            "..BBBWWWWWWBBBD.",
            "..BBBWWWWWWBBB..",
            "..BB.BB..BB.BB..",
            "..WW.WW..WW.WW..",
        ],
        [
            "................",
            "................",
            "...BBBBBBBBBB...",
            ".DDBBBBBBBBBBDD.",
            ".DDBBEBBBBEBBDD.",
            ".DDBBEBBBBEBBDD.",
            ".DDBBBWWWWBBBDD.",
            "..DBBWWNNWWBBD..",
            "....BWWWWWWB....",
            "....BBWTTWBB....",
            "....RRRTGRRR...D",
            "...BBBBBBBBBB.D.",
            "..BBBWWWWWWBBB..",
            "..BBBWWWWWWBBB..",
            "..BB.BB..BB.BB..",
            "..WW.WW..WW.WW..",
        ],
    ],
    palette: &[
        ('B', 0xD9A066),
        ('D', 0x8F563B),
        ('W', 0xF6E7D0),
        ('E', 0x222034),
        ('N', 0x3B2A26),
        ('T', 0xE0607E),
        ('R', 0xD9364A),
        ('G', 0xF2B63D),
    ],
};

pub const DUCK: Sprite = Sprite {
    poses: [
        [
            "................",
            "......YYYY......",
            ".....YYYYYY.....",
            "....YYEYYEYY....",
            "....YYYYYYYY....",
            "....YYOOOOYY....",
            ".....YOOOOY.....",
            "....YYYYYYYY....",
            "...YYYYYYYYYY...",
            "..LYYYYYYYYYYL..",
            "..LLYYYYYYYYLL..",
            "..LLYYYYYYYYLL..",
            "...YYYYYYYYYY...",
            "....YYYYYYYY....",
            ".....OO..OO.....",
            "....OOO..OOO....",
        ],
        [
            "................",
            "......YYYY......",
            ".....YYYYYY.....",
            "....YYEYYEYY....",
            "....YYYYYYYY....",
            "....YYOOOOYY....",
            ".....YOOOOY.....",
            ".L..YYYYYYYY..L.",
            ".LLYYYYYYYYYYLL.",
            ".LLYYYYYYYYYYLL.",
            "...YYYYYYYYYY...",
            "...YYYYYYYYYY...",
            "...YYYYYYYYYY...",
            "....YYYYYYYY....",
            ".....OO..OO.....",
            "....OOO..OOO....",
        ],
    ],
    palette: &[
        ('Y', 0xFBD84B),
        ('L', 0xE9B62E),
        ('O', 0xF28C28),
        ('E', 0x222034),
    ],
};

pub const CAT: Sprite = Sprite {
    poses: [
        [
            "................",
            "..GG........GG..",
            "..GPG......GPG..",
            "..GGGGGGGGGGGG..",
            "..GGSGGGGGGSGG..",
            "..GGEEGGGGEEGG..",
            "..GGEEGGGGEEGG..",
            "..GGGGGPPGGGGG..",
            "..GGGWWWWWWGGG..",
            "...GGGWWWWGGG...",
            "....GGGGGGGG....",
            "...GGGGGGGGGG.S.",
            "..GGGWWWWWWGGGS.",
            "..GGGWWWWWWGGGS.",
            "..GG.GG..GG.GGS.",
            "..SS.SS..SS.SS..",
        ],
        [
            "................",
            "..GG........GG..",
            "..GPG......GPG..",
            "..GGGGGGGGGGGG..",
            "..GGSGGGGGGSGG..",
            "..GGGGGGGGGGGG..",
            "..GGEEGGGGEEGG..",
            "..GGGGGPPGGGGG..",
            "..GGGWWWWWWGGG..",
            "...GGGWWWWGGG...",
            "....GGGGGGGG...S",
            "...GGGGGGGGGG..S",
            "..GGGWWWWWWGGGS.",
            "..GGGWWWWWWGGG..",
            "..GG.GG..GG.GG..",
            "..SS.SS..SS.SS..",
        ],
    ],
    palette: &[
        ('G', 0x9BADB7),
        ('S', 0x696A6A),
        ('W', 0xF3F4F6),
        ('P', 0xE8899B),
        ('E', 0x3E8948),
    ],
};

pub const NINJA: Sprite = Sprite {
    poses: [
        [
            "................",
            ".....KKKKKK.....",
            "....KKKKKKKK....",
            ".RRRRRRRRRRR....",
            "..R.KSSSSSSK....",
            "....KSESSESK....",
            "....KKKKKKKK....",
            ".....KKKKKK.....",
            "....KKKKKKKK....",
            "...KKKKRRKKKK.B.",
            "..KK.KKRRKK.KKB.",
            "..SS.KKKKKK.SSB.",
            ".....KKKKKK...H.",
            ".....KK..KK.....",
            ".....KK..KK.....",
            "....KKK..KKK....",
        ],
        [
            "................",
            ".....KKKKKK...B.",
            "....KKKKKKKK..B.",
            "..RRRRRRRRRR..B.",
            ".R..KSSSSSSK..B.",
            "....KSESSESK..H.",
            "....KKKKKKKK.SS.",
            ".....KKKKKK.KK..",
            "....KKKKKKKKK...",
            "...KKKKRRKKK....",
            "..KK.KKRRKK.....",
            "..SS.KKKKKK.....",
            ".....KKKKKK.....",
            ".....KK..KK.....",
            ".....KK..KK.....",
            "....KKK..KKK....",
        ],
    ],
    palette: &[
        ('K', 0x2D2B3F),
        ('S', 0xEEC39A),
        ('R', 0xD9364A),
        ('E', 0x15141F),
        ('B', 0xCBDBFC),
        ('H', 0x8A6F30),
    ],
};

pub const KNIGHT: Sprite = Sprite {
    poses: [
        [
            ".......RR.......",
            "......RRRR......",
            ".....AAAAAA.....",
            "....AAAAAAAA....",
            "....ADDDDDDA....",
            "....ADSSSSDA....",
            "....AAAAAAAA....",
            ".....AAAAAA.....",
            ".B..AAAAAAAA....",
            ".B.AAAAGGAAAA.GG",
            ".B.AA.AAAA.AAGRG",
            ".HHAA.AAAA.AAGRG",
            ".H...AAAAAA..GG.",
            ".....AA..AA.....",
            ".....DD..DD.....",
            "....DDD..DDD....",
        ],
        [
            ".B.....RR.......",
            ".B....RRRR......",
            ".B...AAAAAA.....",
            ".B..AAAAAAAA....",
            ".B..ADDDDDDA....",
            ".HH.ADSSSSDA....",
            ".H..AAAAAAAA....",
            ".AA..AAAAAA.....",
            "..AAAAAAAAAA....",
            "...AAAAGGAAAA.GG",
            "......AAAA.AAGRG",
            "......AAAA.AAGRG",
            ".....AAAAAA..GG.",
            ".....AA..AA.....",
            ".....DD..DD.....",
            "....DDD..DDD....",
        ],
    ],
    palette: &[
        ('A', 0xC0CBDC),
        ('D', 0x5A6988),
        ('S', 0xEEC39A),
        ('R', 0xD9364A),
        ('G', 0xF2B63D),
        ('B', 0xE6EEF8),
        ('H', 0x8A6F30),
    ],
};

pub const ROBOT: Sprite = Sprite {
    poses: [
        [
            ".......RR.......",
            ".......DD.......",
            "....MMMMMMMM....",
            "...MMMMMMMMMM...",
            "...MDDDDDDDDM...",
            "...MDCCDDCCDM...",
            "...MDCCDDCCDM...",
            "...MDDDDDDDDM...",
            "...MMMMMMMMMM...",
            ".....DDDDDD.....",
            "..MMMMMMMMMMMM..",
            "..MDMMMCCMMMDM..",
            "..MDMMMMMMMMDM..",
            "..DD.MMMMMM.DD..",
            ".....MM..MM.....",
            "....DDD..DDD....",
        ],
        [
            ".......YY.......",
            ".......DD.......",
            "....MMMMMMMM....",
            "...MMMMMMMMMM...",
            "...MDDDDDDDDM...",
            "...MDDDDDDDDM...",
            "...MDCCDDCCDM...",
            "...MDDDDDDDDM...",
            "...MMMMMMMMMM...",
            ".....DDDDDD.....",
            "..MMMMMMMMMMMM..",
            "..MDMMMYYMMMDM..",
            "..MDMMMMMMMMDM..",
            "..DD.MMMMMM.DD..",
            ".....MM..MM.....",
            "....DDD..DDD....",
        ],
    ],
    palette: &[
        ('M', 0xB8C4D6),
        ('D', 0x4A5670),
        ('C', 0x4FD1E8),
        ('R', 0xE0485A),
        ('Y', 0xF7D34A),
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pose is a whole grid, and every letter in it has a colour.
    #[test]
    fn every_character_is_drawn_whole() {
        for (name, sprite) in [
            ("dog", &DOG),
            ("duck", &DUCK),
            ("cat", &CAT),
            ("ninja", &NINJA),
            ("knight", &KNIGHT),
            ("robot", &ROBOT),
        ] {
            for (pose, rows) in sprite.poses.iter().enumerate() {
                for (y, row) in rows.iter().enumerate() {
                    assert_eq!(row.len(), SIDE, "{name}, pose {pose}, row {y}");
                    for letter in row.chars().filter(|letter| *letter != '.') {
                        assert!(
                            sprite.palette.iter().any(|(of, _)| *of == letter),
                            "{name}, pose {pose}, row {y}: `{letter}` has no colour"
                        );
                    }
                }
            }
            // The two poses differ, or it would not be seen to move.
            assert_ne!(sprite.poses[0], sprite.poses[1], "{name}");
        }
    }

    #[test]
    fn at_rest_it_is_grey() {
        let grey = at_rest(rgb(0xD9364A));
        assert_eq!(grey.s, 0.);
        assert!(grey.a < 1.);
    }
}
