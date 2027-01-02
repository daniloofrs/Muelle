//! The mascot pulled away from what it holds on to: its hands stay, and its
//! arms are as long as it takes. Set once per pointer message while it is
//! pulled; the bounce back is one animation, like all its other ways.
use std::time::Duration;

use anyhow::Result;
use windows::{
    UI::{
        Color,
        Composition::{AnimationIterationBehavior, ContainerVisual, SpriteVisual},
    },
    core::h,
};
use windows_numerics::{Vector2, Vector3};

use super::{super::art, Character, Face, Gfx, Hold, Point, span, sprite};

/// The length an arm is drawn at, before it is scaled to its own.
const LENGTH: f32 = 10.0;
const FACES: [Face; 2] = [Face::Happy, Face::Sad];

pub struct Rubber {
    pub hold: Hold,
    pub root: ContainerVisual,
    faces: [SpriteVisual; 2],
    arms: [ContainerVisual; 2],
    fists: [SpriteVisual; 2],
    /// From the corner of its body: each shoulder, and each hand at rest.
    joints: [(Vector2, Vector2); 2],
    cell: f32,
}

/// An arm between its shoulder and its hand: degrees from upright, and its
/// scale, thinner the longer it is.
fn arm(shoulder: Vector2, hand: Vector2, rest: f32) -> (f32, Vector3) {
    let (dx, dy) = (hand.X - shoulder.X, hand.Y - shoulder.Y);
    let length = dx.hypot(dy);
    let thin = (rest / length.max(1.0)).powf(0.35).clamp(0.65, 1.0);
    (
        dx.atan2(-dy).to_degrees(),
        Vector3::new(thin, length / LENGTH, 1.0),
    )
}

/// Back from `from` to where it hung, past it and back again, less each time.
pub fn bounce(from: (f32, f32)) -> Vec<Point> {
    const SECONDS: f32 = 0.9;
    (0..=36)
        .map(|index| {
            let part = index as f32 / 36.0;
            let t = part * SECONDS;
            let wave = (-4.5 * t).exp() * (15.0 * t).cos() * (1.0 - part * part);
            // Little room on the other side of its hands.
            let wave = if wave < 0.0 { wave * 0.15 } else { wave };
            (t, from.0 * wave, from.1 * wave)
        })
        .collect()
}

impl Rubber {
    pub fn new(gfx: &Gfx, character: Character, hold: Hold, cell: f32) -> Result<Self> {
        let c = &gfx.compositor;
        let root = c.CreateContainerVisual()?;
        root.SetOpacity(0.0)?;
        let joints = art::joints(character, hold, false).map(|[shoulder, _, hand]| {
            (
                Vector2::new((shoulder.0 + 1.0) * cell, (shoulder.1 + 1.0) * cell),
                Vector2::new((hand.0 + 1.5) * cell, (hand.1 + 1.0) * cell),
            )
        });
        let solid = |[r, g, b]: [u8; 3]| {
            c.CreateColorBrushWithColor(Color {
                A: 255,
                R: r,
                G: g,
                B: b,
            })
        };
        let limb = || -> Result<ContainerVisual> {
            let limb = c.CreateContainerVisual()?;
            let width = 4.0 * cell;
            limb.SetSize(Vector2::new(width, LENGTH))?;
            // Up from the shoulder, turning around it.
            limb.SetCenterPoint(Vector3::new(width / 2.0, LENGTH, 0.0))?;
            for (color, inset) in [(art::LINE, 0.0), (art::sleeve(character), cell)] {
                let side = c.CreateSpriteVisual()?;
                side.SetBrush(&solid(color)?)?;
                side.SetSize(Vector2::new(width - 2.0 * inset, LENGTH))?;
                side.SetOffset(Vector3::new(inset, 0.0, 0.0))?;
                limb.Children()?.InsertAtTop(&side)?;
            }
            root.Children()?.InsertAtTop(&limb)?;
            Ok(limb)
        };
        let arms = [limb()?, limb()?];
        let face = |face| -> Result<SpriteVisual> {
            let visual = sprite(gfx, &art::workout_image(character, face, cell as u32))?;
            root.Children()?.InsertAtTop(&visual)?;
            Ok(visual)
        };
        let faces = [face(FACES[0])?, face(FACES[1])?];
        let fist = || -> Result<SpriteVisual> {
            let visual = sprite(gfx, &art::fist_image(character, cell as u32))?;
            root.Children()?.InsertAtTop(&visual)?;
            Ok(visual)
        };
        let fists = [fist()?, fist()?];
        Ok(Self {
            hold,
            root,
            faces,
            arms,
            fists,
            joints,
            cell,
        })
    }

    /// With this face, or away.
    pub fn show(&self, face: Option<Face>) -> Result<()> {
        for (of, visual) in FACES.iter().zip(&self.faces) {
            visual.StopAnimation(h!("Offset"))?;
            visual.SetOffset(Vector3::new(0.0, 0.0, 0.0))?;
            visual.SetOpacity(if Some(*of) == face { 1.0 } else { 0.0 })?;
        }
        self.root
            .SetOpacity(if face.is_some() { 1.0 } else { 0.0 })?;
        Ok(())
    }

    /// It shakes from the effort, wherever it is pulled.
    pub fn tremble(&self, gfx: &Gfx) -> Result<()> {
        let shake = gfx.compositor.CreateVector3KeyFrameAnimation()?;
        shake.SetDuration(span(Duration::from_millis(150)))?;
        for (part, side) in [(0.0, 0.0), (0.25, 1.0), (0.75, -1.0), (1.0, 0.0)] {
            shake.InsertKeyFrame(part, Vector3::new(side * self.cell * 0.6, 0.0, 0.0))?;
        }
        shake.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        for visual in &self.faces {
            visual.StartAnimation(h!("Offset"), &shake)?;
        }
        Ok(())
    }

    /// Each hand from the corner of a body moved `by` from where it hung.
    fn hand(&self, side: usize, by: (f32, f32)) -> Vector2 {
        let hand = self.joints[side].1;
        Vector2::new(hand.X - by.0, hand.Y - by.1)
    }

    fn fist(&self, hand: Vector2) -> Vector3 {
        Vector3::new(hand.X - 2.5 * self.cell, hand.Y - 2.5 * self.cell, 0.0)
    }

    fn rest(&self, side: usize) -> f32 {
        let (shoulder, hand) = self.joints[side];
        (hand.X - shoulder.X).hypot(hand.Y - shoulder.Y)
    }

    /// Its body is moved `by` from where it hung.
    pub fn reach(&self, by: (f32, f32)) -> Result<()> {
        for side in 0..2 {
            let shoulder = self.joints[side].0;
            let hand = self.hand(side, by);
            let (angle, scale) = arm(shoulder, hand, self.rest(side));
            let limb = &self.arms[side];
            limb.StopAnimation(h!("RotationAngleInDegrees"))?;
            limb.StopAnimation(h!("Scale"))?;
            limb.SetOffset(Vector3::new(
                shoulder.X - 2.0 * self.cell,
                shoulder.Y - LENGTH,
                0.0,
            ))?;
            limb.SetRotationAngleInDegrees(angle)?;
            limb.SetScale(scale)?;
            self.fists[side].StopAnimation(h!("Offset"))?;
            self.fists[side].SetOffset(self.fist(hand))?;
        }
        Ok(())
    }

    /// The same all along `way`, in time with the body's own animation.
    pub fn follow(&self, gfx: &Gfx, way: &[Point]) -> Result<()> {
        let c = &gfx.compositor;
        let linear = c.CreateLinearEasingFunction()?;
        let seconds = way.last().map_or(0.0, |end| end.0).max(0.01);
        let time = span(Duration::from_secs_f32(seconds));
        for side in 0..2 {
            let turn = c.CreateScalarKeyFrameAnimation()?;
            let stretch = c.CreateVector3KeyFrameAnimation()?;
            let hold = c.CreateVector3KeyFrameAnimation()?;
            turn.SetDuration(time)?;
            stretch.SetDuration(time)?;
            hold.SetDuration(time)?;
            for &(t, dx, dy) in way {
                let part = (t / seconds).clamp(0.0, 1.0);
                let hand = self.hand(side, (dx, dy));
                let (angle, scale) = arm(self.joints[side].0, hand, self.rest(side));
                turn.InsertKeyFrameWithEasingFunction(part, angle, &linear)?;
                stretch.InsertKeyFrameWithEasingFunction(part, scale, &linear)?;
                hold.InsertKeyFrameWithEasingFunction(part, self.fist(hand), &linear)?;
            }
            self.arms[side].StartAnimation(h!("RotationAngleInDegrees"), &turn)?;
            self.arms[side].StartAnimation(h!("Scale"), &stretch)?;
            self.fists[side].StartAnimation(h!("Offset"), &hold)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_bounces_back_to_where_it_hung() {
        let way = bounce((40.0, 200.0));
        assert_eq!(way.first(), Some(&(0.0, 40.0, 200.0)));
        assert_eq!(way.last().map(|&(_, x, y)| (x, y)), Some((0.0, 0.0)));
        assert!(way.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(way.iter().all(|&(.., y)| (-30.0..=200.0).contains(&y)));
    }

    #[test]
    fn a_pulled_arm_reaches_its_hand_and_gets_thinner() {
        let (shoulder, rest) = (Vector2::new(10.0, 40.0), 40.0);
        let (angle, short) = arm(shoulder, Vector2::new(10.0, 0.0), rest);
        assert_eq!((angle, short.X, short.Y * LENGTH), (0.0, 1.0, 40.0));
        let (_, long) = arm(shoulder, Vector2::new(10.0, -160.0), rest);
        assert_eq!(long.Y * LENGTH, 200.0);
        assert!(long.X < 1.0);
        // To the left side of the screen.
        assert_eq!(arm(shoulder, Vector2::new(-30.0, 40.0), rest).0, -90.0);
    }
}
