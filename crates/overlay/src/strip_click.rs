//! A click on a place of the suggestion strip is chosen as a button is: on the release of the left
//! button over the place it went down on. A release elsewhere, a lost mouse capture, or a place that moved or went
//! away while the button was down chooses nothing. The press is held by the place's click window (mouse capture), so
//! the release never reaches the field under the strip.
//!
//! A press that moves farther than the system's drag threshold (`SM_CXDRAG`, `SM_CYDRAG`) drags the strip instead:
//! the strip follows the pointer, and the release leaves it there and chooses nothing.

use crate::Rect;

/// How a press of the strip ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Release {
    /// Released over the place it went down on, without a drag: that place is chosen.
    Chose(usize),
    /// The strip was dragged: its panel's top-left corner is now here (screen pixels).
    Moved((i32, i32)),
    Nothing,
}

#[derive(Debug, Default)]
pub(crate) struct StripPress {
    /// The place the left button went down on.
    pressed: Option<usize>,
    /// Where each place's click window is now, in place order.
    places: Vec<Rect>,
    /// The pointer at the press and the panel's top-left corner then, screen pixels.
    start: (i32, i32),
    origin: (i32, i32),
    /// While the press drags the strip: where its panel's top-left corner is now.
    dragged: Option<(i32, i32)>,
}

impl StripPress {
    /// The left button went down over place `row` with the pointer at `pointer`, the strip's panel at `origin`; a
    /// row with no place is no press.
    pub(crate) fn press(&mut self, row: usize, pointer: (i32, i32), origin: (i32, i32)) {
        self.pressed = (row < self.places.len()).then_some(row);
        (self.start, self.origin, self.dragged) = (pointer, origin, None);
    }

    /// Whether a press waits for its release.
    pub(crate) fn is_pressed(&self) -> bool {
        self.pressed.is_some()
    }

    /// The pointer moved to `pointer` with the button down: once it went farther than `threshold` (`SM_CXDRAG`,
    /// `SM_CYDRAG`) across or down from the press, the press drags the strip, and the result is where the panel's
    /// top-left corner should go (the caller keeps it on the monitor and tells [`StripPress::moved_to`]).
    pub(crate) fn motion(&mut self, pointer: (i32, i32), threshold: (i32, i32)) -> Option<(i32, i32)> {
        self.pressed?;
        let (dx, dy) = (pointer.0 - self.start.0, pointer.1 - self.start.1);
        if self.dragged.is_none() && dx.abs() <= threshold.0 && dy.abs() <= threshold.1 {
            return None;
        }
        self.dragged.get_or_insert(self.origin);
        Some((self.origin.0 + dx, self.origin.1 + dy))
    }

    /// The dragged strip's panel is now at `at`.
    pub(crate) fn moved_to(&mut self, at: (i32, i32)) {
        if self.dragged.is_some() {
            self.dragged = Some(at);
        }
    }

    /// The left button went up over place `over` (`None`: outside every place): the place chosen, if it is the one
    /// pressed and the press did not drag; where the strip went, if it dragged. The press ends either way.
    pub(crate) fn release(&mut self, over: Option<usize>) -> Release {
        let Some(row) = self.pressed.take() else { return Release::Nothing };
        match self.dragged.take() {
            Some(at) => Release::Moved(at),
            None if Some(row) == over => Release::Chose(row),
            None => Release::Nothing,
        }
    }

    /// The mouse capture went elsewhere: the press ends without a choice; a drag ends where the strip is.
    pub(crate) fn cancel(&mut self) -> Option<(i32, i32)> {
        self.pressed = None;
        self.dragged.take()
    }

    /// The strip is drawn anew or hidden while the press drags it: the drag ends without a drop, the strip goes
    /// where the new request puts it (the windows the drag moves were found at the press and
    /// would go on moving from where they were then, the click windows apart from the new places). Returns `true`
    /// when a drag ended (the caller lets the capture go); a press that does not drag goes on.
    pub(crate) fn end_drag(&mut self) -> bool {
        if self.dragged.is_none() {
            return false;
        }
        (self.pressed, self.dragged) = (None, None);
        true
    }

    /// The click windows go over `places`. Returns `true` when a press was waiting and its place moved or went away:
    /// that press ends without a choice (the caller lets the capture go). A drag goes on: it moves the places itself.
    pub(crate) fn place(&mut self, places: &[Rect]) -> bool {
        let moved = self.dragged.is_none() && self.pressed.is_some_and(|row| self.places.get(row) != places.get(row));
        self.places = places.to_vec();
        if moved {
            self.pressed = None;
        }
        moved
    }
}

/// Where the strip is drawn: the place the user dropped it, until a request of the loop brings a
/// saved place other than the last one seen; then the request's place. The loop draws the shown strip again with
/// the dropped place as soon as it hears the drop, so the drop is forgotten then and the overlay knows the place the
/// loop knows: a later return to the caret (`None`) is a change, and the strip goes back.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StripPlace {
    /// The saved place of the last strip request.
    seen: Option<(i32, i32)>,
    /// Where the user dropped the strip, not yet brought by a request.
    dropped: Option<(i32, i32)>,
}

impl StripPlace {
    /// At the caret, nothing dropped.
    pub(crate) const fn new() -> Self {
        Self { seen: None, dropped: None }
    }

    /// The strip was dropped with its panel at `at`.
    pub(crate) fn drop_at(&mut self, at: (i32, i32)) {
        self.dropped = Some(at);
    }

    /// A strip request with saved place `at`: where to draw it (`None`: at the caret).
    pub(crate) fn request(&mut self, at: Option<(i32, i32)>) -> Option<(i32, i32)> {
        if self.seen != at {
            (self.seen, self.dropped) = (at, None);
        }
        self.dropped.or(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A redraw during a drag ends the drag without a drop; a press that has not dragged
    /// is left alone.
    #[test]
    fn a_redraw_during_a_drag_ends_it_without_a_drop() {
        let mut s = StripPress::default();
        assert!(!s.place(&[Rect { x: 0, y: 10, w: 40, h: 20 }, Rect { x: 40, y: 10, w: 40, h: 20 }]));
        s.press(1, (50, 20), (0, 10));
        assert!(!s.end_drag(), "no drag yet");
        assert!(s.is_pressed());
        assert_eq!(s.motion((90, 20), (4, 4)), Some((40, 10)));
        assert!(s.end_drag(), "the drag ends");
        assert!(!s.is_pressed());
        assert_eq!(s.motion((120, 20), (4, 4)), None, "the strip follows the pointer no more");
        assert_eq!(s.release(Some(1)), Release::Nothing, "the release chooses nothing");
        assert_eq!(s.cancel(), None, "and drops nothing");
    }

    /// Dragged from the caret, then returned to it at once, with no show of the strip between
    /// but the redraw with which the loop answers the drop.
    #[test]
    fn a_return_to_the_caret_right_after_the_first_drag_is_seen() {
        let mut place = StripPlace::new();
        assert_eq!(place.request(None), None, "at the caret");
        place.drop_at((300, 40));
        assert_eq!(place.request(None), Some((300, 40)), "a request sent before the loop heard the drop keeps it");
        assert_eq!(place.request(Some((300, 40))), Some((300, 40)), "the loop draws the strip again with the drop");
        assert_eq!(place.request(None), None, "«Вернуть к курсору»: back at the caret");
        place.drop_at((10, 10));
        assert_eq!(place.request(None), Some((10, 10)));
        assert_eq!(place.request(Some((10, 10))), Some((10, 10)));
        assert_eq!(place.request(Some((10, 10))), Some((10, 10)));
    }

    fn rect(x: i32) -> Rect {
        Rect { x, y: 10, w: 40, h: 20 }
    }

    fn strip() -> StripPress {
        let mut s = StripPress::default();
        assert!(!s.place(&[rect(0), rect(40), rect(80)]));
        s
    }

    #[test]
    fn a_release_over_the_pressed_place_chooses_it_once() {
        let mut s = strip();
        s.press(2, (0, 0), (0, 0));
        assert!(s.is_pressed());
        assert_eq!(s.release(Some(2)), Release::Chose(2));
        assert!(!s.is_pressed());
        assert_eq!(s.release(Some(2)), Release::Nothing, "one press, one choice");
    }

    #[test]
    fn a_release_elsewhere_or_without_a_press_chooses_nothing() {
        let mut s = strip();
        s.press(1, (0, 0), (0, 0));
        assert_eq!(s.release(Some(2)), Release::Nothing, "dragged onto another place");
        s.press(1, (0, 0), (0, 0));
        assert_eq!(s.release(None), Release::Nothing, "dragged off the strip");
        assert_eq!(s.release(Some(1)), Release::Nothing, "no press");
        s.press(7, (0, 0), (0, 0));
        assert!(!s.is_pressed(), "no place under that row");
    }

    #[test]
    fn a_lost_capture_ends_the_press() {
        let mut s = strip();
        s.press(0, (0, 0), (0, 0));
        assert_eq!(s.cancel(), None);
        assert_eq!(s.release(Some(0)), Release::Nothing);
    }

    #[test]
    fn a_place_that_moves_or_goes_away_under_the_press_ends_it_and_a_redraw_in_place_does_not() {
        let mut s = strip();
        s.press(1, (0, 0), (0, 0));
        assert!(!s.place(&[rect(0), rect(40), rect(80)]), "the same places drawn again");
        assert_eq!(s.release(Some(1)), Release::Chose(1));

        s.press(1, (0, 0), (0, 0));
        assert!(!s.place(&[rect(5), rect(40)]), "another place moved, the pressed one stayed");
        assert!(s.is_pressed());
        assert!(s.place(&[rect(0), rect(50), rect(80)]), "the pressed place moved");
        assert_eq!(s.release(Some(1)), Release::Nothing);

        s.press(1, (0, 0), (0, 0));
        assert!(s.place(&[]), "the strip went away");
        assert_eq!(s.release(Some(1)), Release::Nothing);
        assert!(!s.place(&[]), "nothing pressed, nothing to end");
    }

    /// A press that stays within the drag threshold is a click; past it the strip follows the pointer, the release
    /// leaves it there and chooses nothing.
    #[test]
    fn a_press_moved_past_the_drag_threshold_drags_the_strip_and_chooses_nothing() {
        let mut s = strip();
        s.press(1, (100, 50), (60, 30));
        assert_eq!(s.motion((104, 53), (4, 4)), None, "within the threshold");
        assert_eq!(s.release(Some(1)), Release::Chose(1), "a click with a shaky hand");

        s.press(1, (100, 50), (60, 30));
        assert_eq!(s.motion((105, 50), (4, 4)), Some((65, 30)), "past it across");
        assert_eq!(s.motion((101, 51), (4, 4)), Some((61, 31)), "a drag goes on back near the start");
        assert!(!s.place(&[rect(10), rect(50), rect(90)]), "a redraw during the drag does not end it");
        s.moved_to((61, 31));
        assert_eq!(s.release(Some(1)), Release::Moved((61, 31)));
        assert!(!s.is_pressed());

        s.press(0, (100, 50), (60, 30));
        assert_eq!(s.motion((100, 40), (4, 4)), Some((60, 20)), "past it down");
        s.moved_to((60, 25));
        assert_eq!(s.release(None), Release::Moved((60, 25)), "kept on the monitor by the caller");
        // no press: no drag
        assert_eq!(s.motion((300, 300), (4, 4)), None);
        // a lost capture during a drag ends it where the strip is
        s.press(0, (100, 50), (60, 30));
        s.motion((200, 50), (4, 4));
        s.moved_to((160, 30));
        assert_eq!(s.cancel(), Some((160, 30)));
        assert_eq!(s.release(Some(0)), Release::Nothing);
    }
}
