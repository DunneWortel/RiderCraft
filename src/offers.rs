//! What Search Everywhere offers besides places in the code: commands and
//! settings.

use std::ops::Range;

use gpui_kit::{Action, SharedString};

use crate::csharp::matched;

/// What happens when it is chosen.
pub enum Goal {
    Run(Box<dyn Action>),
    /// Shows a page of the settings.
    Settings(usize),
}

pub struct Offer {
    pub name: SharedString,
    /// Where it belongs, shown behind the name.
    pub note: SharedString,
    pub keys: Option<SharedString>,
    /// A command may have nothing to do where the cursor is.
    pub works: bool,
    pub goal: Goal,
}

/// The places in `offers` that fit, best first, each with the matched parts
/// of its name. Commands go before settings that fit as well.
pub fn rank(typed: &str, offers: &[Offer]) -> Vec<(usize, Vec<Range<usize>>)> {
    let mut ranked: Vec<_> = offers
        .iter()
        .enumerate()
        .filter_map(|(at, offer)| {
            let (rank, ranges) = matched(typed, &offer.name).or_else(|| any_order(typed, &offer.name))?;
            Some((rank, matches!(offer.goal, Goal::Settings(_)), at, ranges))
        })
        .collect();
    if typed.is_empty() {
        ranked.sort_by_key(|(_, settings, at, _)| (*settings, offers[*at].name.to_lowercase()));
    } else {
        ranked.sort_by_key(|(rank, settings, at, _)| (*rank, *settings, offers[*at].name.len(), *at));
    }
    ranked.into_iter().map(|(_, _, at, ranges)| (at, ranges)).collect()
}

/// `solution open` also finds "Open solution".
fn any_order(typed: &str, name: &str) -> Option<(u8, Vec<Range<usize>>)> {
    let low = name.to_ascii_lowercase();
    let mut ranges = Vec::new();
    for word in typed.split_whitespace() {
        let word = word.to_ascii_lowercase();
        let starts = |at: &usize| *at == 0 || !low.as_bytes()[at - 1].is_ascii_alphanumeric();
        let at = low.match_indices(&word).map(|(at, _)| at).find(starts)?;
        ranges.push(at..at + word.len());
    }
    ranges.sort_by_key(|range| range.start);
    // Parts that overlap cannot be marked.
    let apart = ranges.windows(2).all(|two| two[0].end <= two[1].start);
    Some((5, if apart { ranges } else { Vec::new() }))
}

#[cfg(test)]
mod tests {
    use super::{Goal, Offer, rank};

    #[test]
    fn commands_go_before_settings_and_words_in_any_order() {
        let offer = |name: &'static str| Offer {
            name: name.into(),
            note: "".into(),
            keys: None,
            works: true,
            goal: Goal::Settings(0),
        };
        let mut offers = ["Open solution", "Open solution in a new window", "Zoom", "Open"].map(offer);
        offers[3].goal = Goal::Run(Box::new(gpui_kit::base::actions::Cancel));
        let names = |typed: &str| rank(typed, &offers).into_iter().map(|(at, _)| at).collect::<Vec<_>>();
        assert_eq!(names("open"), [3, 0, 1]);
        assert_eq!(names("os"), [0, 1]);
        assert_eq!(names("sol op"), [0, 1]);
        assert_eq!(rank("sol op", &offers)[0].1, [0..2, 5..8]);
        assert_eq!(names("op x"), [0usize; 0]);
        assert_eq!(names(""), [3, 0, 1, 2]);
    }
}
