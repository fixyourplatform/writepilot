//! Geometry evidence for a baseline fit after the field's font size is known.

use crate::{Rect,pixel::{self,LINE_PAD}};
use std::ops::RangeInclusive;

/// A visual line supplied independently of the pixel fit, containing exactly the
/// before-caret range. A paragraph rectangle or a line from another caret is not evidence.
pub(super) fn current_line(line: Option<Rect>, before: Rect, caret: Rect, field: Rect) -> Option<Rect> {
    let line = line?;
    let right = |r: Rect| r.x.checked_add(r.w);
    if line.w <= 0 || line.h <= 0 || before.w <= 0 || before.h != line.h
        || before.y != line.y || caret.y != line.y || caret.h != line.h
        || before.x < line.x || right(before)? > right(line)?
        || right(before)?.abs_diff(caret.x) > 1
        || !pixel::row_in_field(line, field)
    { return None; }
    Some(line)
}

/// A multiline reflow can move both vertical edges. For the relaxed font
/// candidate, the editor must grow in both axes, retain its previous
/// horizontal span, and place the caret at least one row later in local Y.
pub(super) fn grew_to_later_row(
    old: Rect, old_y: i32, current: Rect, current_y: i32, row_height: i32,
) -> bool {
    let local_y = |field: Rect, y: i32| i64::from(y) - i64::from(field.y);
    let right = |field: Rect| i64::from(field.x) + i64::from(field.w);
    let first = local_y(old, old_y);
    let next = local_y(current, current_y);
    row_height > 0 && old.w > 0 && old.h >= row_height
        && current.w > old.w && current.h > old.h
        && current.x <= old.x && right(current) >= right(old)
        && first >= 0 && first + i64::from(row_height) <= i64::from(old.h)
        && next >= first + i64::from(row_height)
        && next + i64::from(row_height) <= i64::from(current.h)
}

/// The UIA prefix rectangle and the caret delimit the measured advance.
/// Allow one physical pixel of endpoint quantization per edge.
pub(super) fn agrees_with_prefix_width(rendered: f32, measured: i32) -> bool {
    rendered.is_finite() && rendered > 0.0 && measured > 0
        && (rendered - measured as f32).abs() <= 2.0
}

/// Only shifts whose drawn ink remains in the independently identified visual line.
/// The normal R²/RMSE/margin thresholds are then applied to all remaining candidates.
pub(super) fn shifts_for_line(shifts: RangeInclusive<i32>, reference: &[f32], y0: i32, line: Rect) -> Option<RangeInclusive<i32>> {
    let first = reference.iter().position(|&v|v > 0.0)? as i32;
    let last = reference.iter().rposition(|&v|v > 0.0)? as i32;
    let low = (*shifts.start()).max(line.y - LINE_PAD - y0 - first);
    let high = (*shifts.end()).min(line.y + line.h + LINE_PAD - y0 - 1 - last);
    (low <= high).then_some(low..=high)
}

/// A substitute's ascent/descent box is not the source font's box. Fit its
/// complete raster ink to the independently identified current row, with the
/// existing one-font-line maximum displacement. Never search adjacent rows.
pub(super) fn substituted_shifts(reference:&[f32],y0:i32,row:Rect,font_line:f32)->Option<RangeInclusive<i32>> {
    if !font_line.is_finite() || font_line<=0.0 || row.h<=0 || reference.len()<3
        || reference.first().copied()? > 0.0 || reference.last().copied()? > 0.0 { return None; }
    let capture_bottom=y0.checked_add(i32::try_from(reference.len()).ok()?)?;
    if row.y.checked_sub(LINE_PAD)?<y0 || row.y.checked_add(row.h)?.checked_add(LINE_PAD)?>capture_bottom { return None; }
    let reach=font_line.round().max(1.0) as i32;
    shifts_for_line(-reach..=reach,reference,y0,row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel;

    #[test]
    fn observed_reflow_preserves_an_editor_span_and_advances_the_local_row() {
        let old = Rect { x: 763, y: 672, w: 470, h: 24 };
        let current = Rect { x: 719, y: 605, w: 612, h: 48 };
        assert!(grew_to_later_row(old, 673, current, 630, 21));
        // Same row translated, editor relocated, no vertical growth, and
        // stale caret outside the current editor must all fail closed.
        assert!(!grew_to_later_row(old, 673, current, 606, 21));
        assert!(!grew_to_later_row(old, 673, Rect { x: 1234, ..current }, 630, 21));
        assert!(!grew_to_later_row(old, 673, Rect { h: 24, ..current }, 630, 21));
        assert!(!grew_to_later_row(old, 673, current, 673, 21));
        assert!(!grew_to_later_row(current, 630, old, 673, 21));
        assert!(!grew_to_later_row(old, 673, current, 630, 0));
    }

    #[test]
    fn reflow_requires_the_calibrated_pair_to_explain_current_pixel_advance() {
        assert!(agrees_with_prefix_width(24.4, 24));
        assert!(agrees_with_prefix_width(28.9, 27));
        assert!(!agrees_with_prefix_width(24.4, 32));
        assert!(!agrees_with_prefix_width(24.4, 20));
        assert!(!agrees_with_prefix_width(f32::NAN, 24));
        assert!(!agrees_with_prefix_width(0.0, 0));
    }

    #[test]
    fn a_capture_that_cuts_the_proven_source_row_cannot_calibrate_a_substitute() {
        let mut clipped=vec![0.0;43];clipped[5..20].fill(1.0);
        let row=Rect{x:0,y:100,w:100,h:60};
        assert_eq!(substituted_shifts(&clipped,97,row,20.0),None);
        let mut complete=vec![0.0;65];complete[5..20].fill(1.0);
        assert!(substituted_shifts(&complete,97,row,20.0).is_some());
    }

    #[test]
    fn substitute_ink_can_align_inside_its_row_when_the_metric_box_cannot_move() {
        let mut reference=vec![0.0;64];reference[20..38].fill(1.0);
        let row=Rect{x:0,y:24,w:100,h:22};
        assert_eq!(shifts_for_line(0..=0,&reference,0,row),None);
        let allowed=substituted_shifts(&reference,0,row,40.0).unwrap();
        assert!(allowed.contains(&6));
        assert!(!allowed.contains(&30),"the next row cannot compete");
        reference[0]=1.0;
        assert_eq!(substituted_shifts(&reference,0,row,40.0),None,"clipped ink cannot certify a font");
        reference[0]=0.0;reference[63]=1.0;
        assert_eq!(substituted_shifts(&reference,0,row,40.0),None);
        assert_eq!(substituted_shifts(&reference,0,row,f32::NAN),None);
    }

    /// Profiles from the two native rows of a synthetic Telegram replay
    /// (x1608..1721, field y1380..1463). The current
    /// visual row is y1422..1453. BT.601 luma and profile_masked match production.
    /// Its short profile also resembles the earlier row.
    #[test]
    fn a_calibrated_font_fits_the_current_short_visual_row() {
        let mut screen = vec![0.0; 84];
        screen[14..39].copy_from_slice(&[
            0.2458005,0.32183737,0.2071503,0.1299985,0.113572165,0.11624794,
            0.6980823,0.8654674,0.65237105,0.59669983,0.5965511,0.56444174,
            0.8019175,0.8245874,0.5696447,0.5655567,0.5954363,0.6675339,
            0.86799455,0.7094544,0.036940686,0.036940686,0.036940686,0.036940686,0.036940686,
        ]);
        screen[53..73].copy_from_slice(&[
            0.0060205143,0.8747583,1.0,0.64806,0.61431545,0.5628066,
            0.56332684,0.7216441,0.7530103,0.5971458,0.599673,0.6230117,
            0.6806154,0.8840494,0.7126505,0.07529359,0.0755909,0.08272632,0.10755166,0.08369258,
        ]);
        // The proven font's reference belongs five pixels below the native ink,
        // as measured by both the long first line and the short wrapped line.
        let mut reference = vec![0.0; screen.len()];
        for y in 42..74 { reference[y+5] = screen[y]; }
        let unconstrained = pixel::fit(&screen,&reference,-50..=15,19).unwrap();
        assert!(!unconstrained.reliable(&pixel::THRESHOLDS), "the earlier row must remain a genuine competitor");
        let row = Rect {x:8,y:42,w:116,h:32};
        let shifts = shifts_for_line(-50..=15,&reference,0,row).unwrap();
        let fit = pixel::fit(&screen,&reference,shifts,19).unwrap();
        assert!(fit.reliable(&pixel::THRESHOLDS), "known font on the current row: {fit:?}");
        assert_eq!(fit.pixels(),-5);
    }

    #[test]
    fn paragraph_or_stale_line_geometry_cannot_disambiguate_a_fit() {
        let field = Rect {x:1600,y:1380,w:692,h:84};
        let row = Rect {x:1608,y:1422,w:116,h:32};
        let caret = Rect {x:1724,y:1422,w:0,h:32};
        assert_eq!(current_line(Some(row),row,caret,field),Some(row));
        assert_eq!(current_line(None,row,caret,field),None);
        assert_eq!(current_line(Some(row),Rect {h:66,..row},caret,field),None);
        assert_eq!(current_line(Some(row),row,Rect {y:1388,..caret},field),None);
        assert_eq!(current_line(Some(row),row,Rect {x:1750,..caret},field),None);
        assert_eq!(current_line(Some(row),row,caret,Rect {y:1455,..field}),None);
    }

    /// Notion 7.44 page title at 96 dpi: UIA's text line is taller than the `h1`.
    #[test]
    fn a_notion_title_line_sticking_out_of_its_h1_proves_the_row() {
        let title = Rect {x:516,y:329,w:864,h:58};
        let line = Rect {x:525,y:325,w:698,h:65};
        let before = Rect {x:525,y:325,w:697,h:65};
        let caret = Rect {x:1222,y:325,w:1,h:65};
        assert_eq!(current_line(Some(line),before,caret,title),Some(line));
        let wrapped = Rect {x:516,y:329,w:864,h:116};
        let second = Rect {x:525,y:382,w:513,h:65};
        let caret = Rect {x:1037,y:382,w:1,h:65};
        assert_eq!(current_line(Some(second),Rect {w:512,..second},caret,wrapped),Some(second));
        // the paragraph's line under the title is not the title's row
        let para = Rect {x:525,y:416,w:289,h:27};
        assert_eq!(current_line(Some(para),para,Rect {x:814,y:416,w:1,h:27},title),None);
    }

    #[test]
    fn line_constraints_cannot_expand_the_original_search_or_fit_absent_ink() {
        let row = Rect {x:0,y:20,w:100,h:4};
        let reference = [0.0,1.0,1.0,0.0];
        assert_eq!(shifts_for_line(0..=30,&reference,0,row),Some(18..=22));
        assert_eq!(shifts_for_line(20..=21,&reference,0,row),Some(20..=21));
        assert_eq!(shifts_for_line(0..=10,&reference,0,row),None);
        assert_eq!(shifts_for_line(0..=30,&[0.0;4],0,row),None);
    }
}
