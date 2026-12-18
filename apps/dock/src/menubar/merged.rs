//! The notch grown into its popup: one shape from the screen edge down,
//! styled with the menu bar's chosen theme.

use anyhow::Result;
use muelle_shell::icons::IconImage;
use windows::{
    Foundation::TimeSpan,
    UI::{
        Color,
        Composition::{
            CompositionEasingFunction, CompositionRoundedRectangleGeometry, ContainerVisual,
            VisualCollection,
        },
    },
    core::{Interface, h},
};
use windows_numerics::{Vector2, Vector3};

use crate::{gfx::Gfx, scene::Theme};

use super::{
    Look, Span,
    island::{IslandGeometry, island_shadow},
    paint::{add_visual, rgba},
};

/// The curved shoulder at each side of the notch, which content stays out of.
const SHOULDER: f32 = 12.0;
/// The cover's colour without artwork.
const NAVY: [f32; 3] = [13.0, 27.0, 52.0];

/// As wide as the island or what the popup needs, whichever is more, centred
/// on the island and kept on the screen.
pub(super) fn merged_span(island: Span, content: f32, width: f32, scale: f32) -> Span {
    let wide = (content.max(island.width()) + 2.0 * (SHOULDER * scale).round()).min(width);
    let left = ((island.left + island.right - wide) / 2.0)
        .clamp(0.0, width - wide)
        .round();
    Span {
        left,
        right: left + wide.round(),
    }
}

/// The part of the grown notch between its shoulders.
pub(super) fn content_span(merged: Span, scale: f32) -> Span {
    let shoulder = (SHOULDER * scale).round();
    Span {
        left: merged.left + shoulder,
        right: merged.right - shoulder,
    }
}

/// The artwork's predominant colour: its pixels averaged, the vivid ones
/// counting far more than the greys.
fn predominant(image: &IconImage) -> Option<[f32; 3]> {
    let mut sum = [0.0_f32; 3];
    let mut total = 0.0;
    for pixel in image.bgra.as_chunks::<4>().0 {
        if pixel[3] < 200 {
            continue;
        }
        let [blue, green, red] = [pixel[0], pixel[1], pixel[2]].map(f32::from);
        let spread = (red.max(green).max(blue) - red.min(green).min(blue)) / 255.0;
        let weight = 0.02 + spread * spread * spread;
        for (channel, value) in sum.iter_mut().zip([red, green, blue]) {
            *channel += value * weight;
        }
        total += weight;
    }
    (total > 0.0).then(|| sum.map(|channel| channel / total))
}

/// The popup's colour: the artwork's (or generated gradient cover's) colour,
/// dark enough for light text, or pale enough for dark text in the light theme.
pub(super) fn tint_of(
    artwork: Option<&IconImage>,
    fallback: Option<[f32; 3]>,
    light: bool,
) -> [u8; 3] {
    let colour = artwork.and_then(predominant).or(fallback);
    let mixed = match (colour, light) {
        (None, false) => NAVY,
        (None, true) => [244.0, 247.0, 252.0],
        (Some(colour), true) => colour.map(|channel| 255.0 - (255.0 - channel) * 0.18),
        (Some(colour), false) => {
            let brightest = colour.into_iter().fold(1.0_f32, f32::max);
            let scale = (78.0 / brightest).min(1.0);
            colour.map(|channel| channel * scale)
        }
    };
    mixed.map(|channel| channel.clamp(0.0, 255.0) as u8)
}

fn rgb_to_hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = [r / 255.0, g / 255.0, b / 255.0];
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= 1e-5 {
        return [0.0, 0.0, l];
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-5 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-5 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    [h, s, l]
}

fn hsl_to_rgb([h, s, l]: [f32; 3]) -> [f32; 3] {
    if s <= 1e-5 {
        let v = (l * 255.0).clamp(0.0, 255.0);
        return [v, v, v];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |mut t: f32| -> f32 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [
        (hue_to_rgb(h + 1.0 / 3.0) * 255.0).clamp(0.0, 255.0),
        (hue_to_rgb(h) * 255.0).clamp(0.0, 255.0),
        (hue_to_rgb(h - 1.0 / 3.0) * 255.0).clamp(0.0, 255.0),
    ]
}

fn harmonious_variant(primary: [f32; 3], light: bool) -> [f32; 3] {
    let [h, s, l] = rgb_to_hsl(primary);
    let next_h = (h + 24.0 / 360.0).rem_euclid(1.0);
    let next_s = if s > 0.03 { s.clamp(0.18, 1.0) } else { s };
    let delta_l = if light { -0.07 } else { 0.09 };
    let next_l = (l + delta_l).clamp(0.15, 0.88);
    hsl_to_rgb([next_h, next_s, next_l])
}

fn tune_music_bar_color([r, g, b]: [f32; 3], light: bool, translucent: bool) -> Color {
    let lum = 0.299 * r + 0.587 * g + 0.114 * b;
    let [mut r, mut g, mut b] = [r, g, b].map(|c| (lum + (c - lum) * 1.6).clamp(0.0, 255.0));

    let alpha = if light {
        [r, g, b] = [r, g, b].map(|c| 255.0 - (255.0 - c) * 0.56);
        if translucent { 155 } else { 235 }
    } else {
        let brightest = r.max(g).max(b);
        if brightest > 175.0 {
            let scale = 175.0 / brightest;
            [r, g, b] = [r * scale, g * scale, b * scale];
        } else if brightest > 1.0 && brightest < 82.0 {
            let scale = 82.0 / brightest;
            [r, g, b] = [r * scale, g * scale, b * scale];
        }
        if translucent { 166 } else { 235 }
    };

    rgba(
        r.clamp(0.0, 255.0) as u8,
        g.clamp(0.0, 255.0) as u8,
        b.clamp(0.0, 255.0) as u8,
        alpha,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MusicTintColors {
    pub(super) bar: [Color; 2],
    pub(super) island: [Color; 2],
}

fn extract_two_colors(artwork: &IconImage, light: bool) -> Option<[[f32; 3]; 2]> {
    let primary_raw = predominant(artwork)?;
    let [pr, pg, pb] = primary_raw;
    let mut total_weight = 0.0_f32;
    let mut sec_weight = 0.0_f32;
    let mut sec_sum = [0.0_f32; 3];

    for pixel in artwork.bgra.as_chunks::<4>().0 {
        if pixel[3] < 200 {
            continue;
        }
        let [blue, green, red] = [pixel[0], pixel[1], pixel[2]].map(f32::from);
        let spread = (red.max(green).max(blue) - red.min(green).min(blue)) / 255.0;
        let w = 0.02 + spread * spread * spread;
        total_weight += w;
        let dist =
            ((red - pr).powi(2) + (green - pg).powi(2) + (blue - pb).powi(2)).sqrt() / 441.673;
        if dist >= 0.22 {
            let sw = w * dist;
            sec_weight += sw;
            sec_sum[0] += red * sw;
            sec_sum[1] += green * sw;
            sec_sum[2] += blue * sw;
        }
    }

    let secondary_raw = if sec_weight > 0.0 && sec_weight >= total_weight * 0.04 {
        sec_sum.map(|c| c / sec_weight)
    } else {
        harmonious_variant(primary_raw, light)
    };

    Some([primary_raw, secondary_raw])
}

fn tune_music_island_color(
    [r, g, b]: [f32; 3],
    light: bool,
    translucent: bool,
    center_boost: bool,
) -> Color {
    let lum = 0.299 * r + 0.587 * g + 0.114 * b;
    let [mut r, mut g, mut b] = [r, g, b].map(|c| (lum + (c - lum) * 1.95).clamp(0.0, 255.0));

    let alpha = if light {
        [r, g, b] = [r, g, b].map(|c| 255.0 - (255.0 - c) * 0.72);
        if translucent { 240 } else { 255 }
    } else {
        if center_boost {
            [r, g, b] = [r * 1.12, g * 1.12, b * 1.12];
        }
        let max_cap = if center_boost { 235.0 } else { 220.0 };
        let brightest = r.max(g).max(b);
        if brightest > max_cap {
            let scale = max_cap / brightest;
            [r, g, b] = [r * scale, g * scale, b * scale];
        } else if brightest > 1.0 && brightest < 125.0 {
            let scale = 125.0 / brightest;
            [r, g, b] = [r * scale, g * scale, b * scale];
        }
        if translucent { 238 } else { 255 }
    };

    rgba(
        r.clamp(0.0, 255.0) as u8,
        g.clamp(0.0, 255.0) as u8,
        b.clamp(0.0, 255.0) as u8,
        alpha,
    )
}

/// Apple Music-style 2-color palette (`[edge, center]`) for both the calm menu
/// bar gradient and the brighter, higher-saturation music island aurora.
pub(super) fn music_bar_palette(
    artwork: &IconImage,
    light: bool,
    translucent: bool,
) -> Option<MusicTintColors> {
    let [primary_raw, secondary_raw] = extract_two_colors(artwork, light)?;
    Some(MusicTintColors {
        bar: [
            tune_music_bar_color(primary_raw, light, translucent),
            tune_music_bar_color(secondary_raw, light, translucent),
        ],
        island: [
            tune_music_island_color(primary_raw, light, translucent, false),
            tune_music_island_color(secondary_raw, light, translucent, true),
        ],
    })
}

fn opaque([red, green, blue]: [u8; 3]) -> Color {
    rgba(red, green, blue, 250)
}

/// Covers a floating popup in `tint`, as solid as the grown notch: the same
/// colour for the popup of an island that does not grow into it.
pub(super) fn tint_panel(
    gfx: &Gfx,
    look: &Look,
    light: bool,
    content: &VisualCollection,
    size: Vector2,
    radius: f32,
    tint: [u8; 3],
) -> Result<()> {
    let c = &gfx.compositor;
    let line = look.scale.round().max(1.0);
    let edge = tint.map(|channel| {
        if light {
            channel.saturating_sub(28)
        } else {
            channel.saturating_add(28)
        }
    });
    let inner = Vector2::new(size.X - line, size.Y - line);
    let outline = c.CreateRoundedRectangleGeometry()?;
    outline.SetOffset(Vector2::new(line * 0.5, line * 0.5))?;
    outline.SetSize(inner)?;
    outline.SetCornerRadius(Vector2::new(radius, radius))?;
    let shape = c.CreateSpriteShapeWithGeometry(&outline)?;
    shape.SetFillBrush(&c.CreateColorBrushWithColor(opaque(tint))?)?;
    shape.SetStrokeBrush(&c.CreateColorBrushWithColor(opaque(edge))?)?;
    shape.SetStrokeThickness(line)?;
    let visual = c.CreateShapeVisual()?;
    visual.SetSize(size)?;
    visual.Shapes()?.Append(&shape)?;
    content.InsertAtTop(&visual)?;
    Ok(())
}

/// Draws the grown notch using Muelle's active popup `theme` and returns the
/// layer under the row of figures, `bar_height` down and between the
/// shoulders, for the popup's content. With a `tint` it is one solid shape in
/// that colour, curved shoulders and all, instead of the theme's material.
#[expect(clippy::too_many_arguments, reason = "the shape and its two looks")]
pub(super) fn merged_surface(
    gfx: &Gfx,
    look: &Look,
    theme: Theme,
    layers: &VisualCollection,
    span: Span,
    bar_height: f32,
    height: f32,
    tint: Option<[u8; 3]>,
) -> Result<(VisualCollection, ContainerVisual, MergedClip)> {
    let c = &gfx.compositor;
    let geometry = IslandGeometry::new(span, 0.0, look);
    let (width, total) = (geometry.width, bar_height + height);
    let group = c.CreateContainerVisual()?;
    group.SetSize(Vector2::new(width, total))?;
    group.SetOffset(Vector3::new(span.left.round(), 0.0, 0.0))?;
    let content = group.Children()?;
    let scale = geometry.scale;
    let line = scale.round().max(1.0);
    let outline = gfx.island_mask(width, total, scale)?;
    content.InsertAtTop(&island_shadow(
        c,
        &outline.cast()?,
        Vector2::new(width, total),
        geometry,
    )?)?;

    if let Some(tint) = tint {
        // A hairline edge: a paler silhouette with the fill just inside it.
        let edge = tint.map(|channel| {
            if theme.light {
                channel.saturating_sub(28)
            } else {
                channel.saturating_add(28)
            }
        });
        for (colour, inset) in [(edge, 0.0), (tint, line)] {
            let size = Vector2::new(width - 2.0 * inset, total - inset);
            let masked = c.CreateMaskBrush()?;
            masked.SetSource(&c.CreateColorBrushWithColor(opaque(colour))?)?;
            masked.SetMask(&gfx.island_mask(size.X, size.Y, scale)?)?;
            add_visual(c, &content, &masked.cast()?, inset, 0.0, size.X, size.Y)?;
        }
    } else {
        let inset = (SHOULDER * scale).min(width / 5.0).min(total / 2.0);
        let glass_width = (width - inset * 2.0).max(1.0);
        let corner = (22.0 * scale)
            .min(width / 2.0 - inset)
            .min(total - inset)
            .max(1.0);

        if theme.has_backdrop() {
            // The backdrop cannot be used as a mask-brush source. Clip it cleanly
            // inside the notch walls and bottom corners, matching `island_mask`.
            let glass = c.CreateContainerVisual()?;
            glass.SetSize(Vector2::new(glass_width, total))?;
            glass.SetOffset(Vector3::new(inset, 0.0, 0.0))?;
            let clip_rect = c.CreateRoundedRectangleGeometry()?;
            clip_rect.SetSize(Vector2::new(glass_width, total + corner))?;
            clip_rect.SetOffset(Vector2::new(0.0, -corner))?;
            clip_rect.SetCornerRadius(Vector2::new(corner, corner))?;
            glass.SetClip(&c.CreateGeometricClipWithGeometry(&clip_rect)?)?;
            add_visual(
                c,
                &glass.Children()?,
                &c.CreateHostBackdropBrush()?.cast()?,
                0.0,
                0.0,
                glass_width,
                total,
            )?;
            content.InsertAtTop(&glass)?;
        }

        let fill = c.CreateMaskBrush()?;
        fill.SetSource(&c.CreateColorBrushWithColor(theme.popup_fill())?)?;
        fill.SetMask(&outline)?;
        add_visual(c, &content, &fill.cast()?, 0.0, 0.0, width, total)?;

        if let Some(coating) = theme.lens_coating(gfx)? {
            let masked = c.CreateMaskBrush()?;
            masked.SetSource(&coating)?;
            masked.SetMask(&outline)?;
            add_visual(c, &content, &masked.cast()?, 0.0, 0.0, width, total)?;
        }

        // Only a line along the edge, so translucent themes never get
        // double-tinted by a second filled silhouette.
        let rim = c.CreateMaskBrush()?;
        rim.SetSource(&c.CreateColorBrushWithColor(theme.popup_border())?)?;
        rim.SetMask(&gfx.island_outline(width, total, scale, line)?)?;
        add_visual(c, &content, &rim.cast()?, 0.0, 0.0, width, total)?;
    }

    let inner = content_span(span, scale);
    let body = c.CreateContainerVisual()?;
    body.SetSize(Vector2::new(inner.width(), height))?;
    body.SetOffset(Vector3::new(inner.left - span.left, bar_height, 0.0))?;
    content.InsertAtTop(&body)?;
    layers.InsertAtTop(&group)?;
    // The popup opens by uncovering this shape from the island's own size.
    let shape = c.CreateRoundedRectangleGeometry()?;
    group.SetClip(&c.CreateGeometricClipWithGeometry(&shape)?)?;
    let px = |v| geometry.px(v);
    let margin = px(24.0);
    let clip = MergedClip {
        shape,
        left: span.left.round(),
        radius: px(22.0) + margin,
        open: Reveal {
            left: span.left.round() - margin,
            width: width + 2.0 * margin,
            height: total + margin,
        },
    };
    clip.set(clip.open)?;
    Ok((body.Children()?, group, clip))
}

/// The part of the grown notch in view, from the screen edge down.
#[derive(Clone, Copy)]
pub(super) struct Reveal {
    pub(super) left: f32,
    pub(super) width: f32,
    pub(super) height: f32,
}

impl Reveal {
    /// `share` of the way from this one to `other`.
    pub(super) fn towards(self, other: Reveal, share: f32) -> Reveal {
        let mix = |from: f32, to: f32| from + (to - from) * share;
        Reveal {
            left: mix(self.left, other.left),
            width: mix(self.width, other.width),
            height: mix(self.height, other.height),
        }
    }
}

pub(super) struct MergedClip {
    shape: CompositionRoundedRectangleGeometry,
    /// The shape's own left edge, which reveals are measured from.
    left: f32,
    radius: f32,
    pub(super) open: Reveal,
}

impl MergedClip {
    /// The rounded top corners stay above the screen edge.
    fn rect(&self, reveal: Reveal) -> (Vector2, Vector2) {
        (
            Vector2::new(reveal.left - self.left, -self.radius),
            Vector2::new(reveal.width, reveal.height + self.radius),
        )
    }

    fn set(&self, reveal: Reveal) -> Result<()> {
        let (offset, size) = self.rect(reveal);
        self.shape
            .SetCornerRadius(Vector2::new(self.radius, self.radius))?;
        self.shape.SetOffset(offset)?;
        self.shape.SetSize(size)?;
        Ok(())
    }

    /// Moves the edges to `to`, from `from` or from wherever they are now.
    pub(super) fn animate(
        &self,
        gfx: &Gfx,
        from: Option<Reveal>,
        to: Reveal,
        duration: TimeSpan,
        easing: &CompositionEasingFunction,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let (offset, size) = self.rect(to);
        let from = from.map(|reveal| self.rect(reveal));
        for (property, start, end) in [
            (h!("Offset"), from.map(|rect| rect.0), offset),
            (h!("Size"), from.map(|rect| rect.1), size),
        ] {
            let animation = c.CreateVector2KeyFrameAnimation()?;
            animation.SetDuration(duration)?;
            match start {
                Some(start) => animation.InsertKeyFrame(0.0, start)?,
                None => animation.InsertExpressionKeyFrame(0.0, h!("this.StartingValue"))?,
            }
            animation.InsertKeyFrameWithEasingFunction(1.0, end, easing)?;
            self.shape.StartAnimation(property, &animation)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grown_notch_covers_the_island_and_stays_on_screen() {
        let island = Span {
            left: 800.0,
            right: 1100.0,
        };
        let span = merged_span(island, 430.0, 1920.0, 1.0);
        assert_eq!((span.left, span.right), (723.0, 1177.0));
        let wide = merged_span(island, 200.0, 1920.0, 1.0);
        assert_eq!((wide.left, wide.right), (788.0, 1112.0));
        let edge = Span {
            left: 0.0,
            right: 100.0,
        };
        assert_eq!(merged_span(edge, 430.0, 1920.0, 1.0).left, 0.0);
    }

    #[test]
    fn the_colour_follows_the_vivid_part_of_the_artwork() {
        // Three grey pixels and one red one, as BGRA.
        let mut bgra = [128, 128, 128, 255].repeat(3);
        bgra.extend([0, 0, 230, 255]);
        let image = IconImage {
            width: 2,
            height: 2,
            bgra,
        };
        let fallback = Some(crate::gfx::media::cover_palette_color(0));
        let [red, green, blue] = tint_of(Some(&image), fallback, false);
        assert!(red > 60 && red > green + 30 && red > blue + 30 && red <= 78);
        assert_eq!(tint_of(None, None, false), [13, 27, 52]);
        assert_eq!(tint_of(None, None, true), [244, 247, 252]);
    }

    #[test]
    fn gradient_fallback_tints_follow_the_generated_cover_palette() {
        // Preset 0 is warm sunset terracotta -> rose -> deep plum.
        let terracotta_dark = tint_of(None, Some(crate::gfx::media::cover_palette_color(0)), false);
        assert!(
            terracotta_dark[0] > terracotta_dark[1]
                && terracotta_dark[0] > terracotta_dark[2]
                && terracotta_dark != [13, 27, 52],
            "expected warm dark tint for terracotta gradient, got {terracotta_dark:?}"
        );
        // Preset 7 is abyssal navy -> emerald teal.
        let teal_dark = tint_of(None, Some(crate::gfx::media::cover_palette_color(7)), false);
        assert!(
            teal_dark[2] > teal_dark[0] && teal_dark != terracotta_dark,
            "expected distinct cool teal dark tint, got {teal_dark:?}"
        );
        // Every preset stays legible in both dark and light popup themes.
        for palette in 0..12 {
            let colour = crate::gfx::media::cover_palette_color(palette);
            let dark = tint_of(None, Some(colour), false);
            let light = tint_of(None, Some(colour), true);
            assert!(
                dark.into_iter().max().unwrap_or(0) <= 78,
                "palette {palette} too bright for dark popup: {dark:?}"
            );
            assert!(
                light.into_iter().min().unwrap_or(0) >= 200,
                "palette {palette} too dark for light popup: {light:?}"
            );
        }
    }
}

#[cfg(test)]
mod music_bar_tint_tests {
    use anyhow::{Context, Result};

    use super::*;

    fn solid_icon(b: u8, g: u8, r: u8, a: u8) -> IconImage {
        IconImage {
            width: 2,
            height: 2,
            bgra: [b, g, r, a].repeat(4),
        }
    }

    #[test]
    fn returns_none_for_transparent_or_empty_artwork() {
        assert_eq!(
            music_bar_palette(&solid_icon(200, 100, 50, 0), false, true),
            None
        );
        assert_eq!(
            music_bar_palette(
                &IconImage {
                    width: 0,
                    height: 0,
                    bgra: Vec::new(),
                },
                true,
                true,
            ),
            None
        );
    }

    #[test]
    fn two_color_artwork_extracts_distinct_edge_and_center_with_brighter_island() -> Result<()> {
        let mut bgra = [20, 20, 240, 255].repeat(4);
        bgra.extend([235, 30, 10, 255].repeat(2));
        let image = IconImage {
            width: 3,
            height: 2,
            bgra,
        };
        let palette =
            music_bar_palette(&image, false, true).context("expected two-color palette")?;
        let [edge, center] = palette.bar;
        let [i_edge, i_center] = palette.island;
        assert_ne!(edge, center);
        assert_ne!(i_edge, i_center);
        assert_eq!((edge.A, center.A), (166, 166));
        assert_eq!((i_edge.A, i_center.A), (238, 238));
        assert!(edge.R.max(edge.G).max(edge.B) <= 175);
        assert!(i_center.R.max(i_center.G).max(i_center.B) <= 235);
        assert!(i_edge.R.max(i_edge.G).max(i_edge.B) > edge.R.max(edge.G).max(edge.B));
        assert!(center.B > center.R);
        Ok(())
    }

    #[test]
    fn single_color_artwork_synthesizes_harmonious_center_variant() -> Result<()> {
        let palette = music_bar_palette(&solid_icon(30, 5, 25, 255), false, true)
            .context("expected single-color palette")?;
        assert_ne!(palette.bar[0], palette.bar[1]);
        assert_ne!(palette.island[0], palette.island[1]);
        assert_eq!(palette.island[0].A, 238);
        let max_ch = palette.bar[0].R.max(palette.bar[0].G).max(palette.bar[0].B);
        assert!((80..=175).contains(&max_ch));
        Ok(())
    }

    #[test]
    fn light_translucent_keeps_readable_bold_tint() -> Result<()> {
        let palette = music_bar_palette(&solid_icon(20, 180, 30, 255), true, true)
            .context("expected light palette")?;
        let [edge, center] = palette.bar;
        assert_ne!(edge, center);
        assert_eq!((edge.A, center.A), (155, 155));
        assert_eq!((palette.island[0].A, palette.island[1].A), (240, 240));
        assert!(edge.R >= 110 && edge.G >= 110 && edge.B >= 110);
        assert!(edge.G > edge.R && edge.G > edge.B);
        Ok(())
    }

    #[test]
    fn solid_mode_uses_opaque_alpha() -> Result<()> {
        let dark = music_bar_palette(&solid_icon(20, 20, 240, 255), false, false)
            .context("expected dark solid palette")?;
        assert_eq!((dark.bar[0].A, dark.bar[1].A), (235, 235));
        assert_eq!((dark.island[0].A, dark.island[1].A), (255, 255));

        let light = music_bar_palette(&solid_icon(20, 20, 240, 255), true, false)
            .context("expected light solid palette")?;
        assert_eq!((light.bar[0].A, light.bar[1].A), (235, 235));
        assert_eq!((light.island[0].A, light.island[1].A), (255, 255));
        Ok(())
    }
}
