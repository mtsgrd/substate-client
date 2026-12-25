//! Reviews of open pull requests and their place in the merge queue. Each
//! reviewer has a key of their own, so that a bot's comment can't take the
//! place of a person's verdict nobody has read yet.
use super::{branch_words, check_word};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use substate_protocol::github::{self, Verdict};
use substate_protocol::keys::{About, BuiltIn, COMMENTS};

// A pull request leaves when it closes. These only bound what a missed
// delivery or a crowd can leave behind: the oldest go first.
const PULLS: usize = 500;
const REVIEWS: usize = 50;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Pull {
    pub branch: String,
    /// By the reviewer's word, with comments beside the verdict.
    #[serde(default)]
    pub reviews: BTreeMap<String, Review>,
    #[serde(default)]
    pub queue: Option<Place>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Review {
    id: u64,
    commit: String,
    bot: bool,
    verdict: Verdict,
    link: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Place {
    /// GitHub's reason for falling out. Without one it is still queued.
    pub left: Option<String>,
    pub link: String,
}

type Pulls = BTreeMap<u64, Pull>;

fn open<'a>(pulls: &'a mut Pulls, number: u64, branch: &str) -> &'a mut Pull {
    while pulls.len() >= PULLS && !pulls.contains_key(&number) {
        pulls.pop_first();
    }
    let pull = pulls.entry(number).or_default();
    branch.clone_into(&mut pull.branch);
    pull
}

pub(super) fn reviewed(pulls: &mut Pulls, review: &github::Review) {
    let by = check_word(&review.by);
    if review.verdict == Verdict::Dismissed {
        // Only the review it takes back: they may have given another since.
        if let Some(held) = pulls
            .get_mut(&review.pull)
            .and_then(|pull| pull.reviews.get_mut(&by))
            .filter(|held| held.id == review.id)
        {
            held.verdict = Verdict::Dismissed;
        }
        return;
    }
    let pull = open(pulls, review.pull, &review.branch);
    let name = match review.verdict {
        Verdict::Commented => format!("{by}/{COMMENTS}"),
        _ => by,
    };
    // Deliveries can come out of order. GitHub numbers reviews as they come.
    if pull
        .reviews
        .get(&name)
        .is_some_and(|old| old.id > review.id)
        || (pull.reviews.len() >= REVIEWS && !pull.reviews.contains_key(&name))
    {
        return;
    }
    pull.reviews.insert(
        name,
        Review {
            id: review.id,
            commit: review.commit.clone(),
            bot: review.bot,
            verdict: review.verdict,
            link: review.link.clone(),
        },
    );
}

pub(super) fn moved(
    pulls: &mut Pulls,
    number: u64,
    branch: &str,
    state: &github::Pull,
    link: &str,
) {
    let left = match state {
        github::Pull::Closed => {
            pulls.remove(&number);
            return;
        }
        github::Pull::Queued => None,
        github::Pull::Left(reason) => Some(reason.clone()),
    };
    open(pulls, number, branch).queue = Some(Place {
        left,
        link: link.into(),
    });
}

/// Of two pull requests from one branch, the later one's keys win.
pub(super) fn reviews(pulls: &Pulls) -> BTreeMap<String, BuiltIn> {
    let mut keys = BTreeMap::new();
    for pull in pulls.values() {
        for (by, review) in &pull.reviews {
            let branch = pull.branch.clone();
            let about = match review.verdict {
                Verdict::Dismissed => None,
                Verdict::Approved | Verdict::ChangesRequested if !review.bot => {
                    Some(About::Branch(branch))
                }
                _ => Some(About::Note(branch)),
            };
            let word = match review.verdict {
                Verdict::Approved => "approved",
                Verdict::ChangesRequested => "changes requested",
                Verdict::Commented => "commented",
                Verdict::Dismissed => "dismissed",
            };
            let key = format!("{}/{by}", branch_words(&pull.branch));
            let built_in = BuiltIn {
                value: word.into(),
                commit: Some(review.commit.clone()),
                link: Some(review.link.clone()),
                about,
                detail: None,
            };
            keys.insert(key, built_in);
        }
    }
    keys
}

pub(super) fn queue(pulls: &Pulls) -> BTreeMap<String, BuiltIn> {
    let mut keys = BTreeMap::new();
    for pull in pulls.values() {
        let Some(place) = &pull.queue else { continue };
        let built_in = BuiltIn {
            value: if place.left.is_some() {
                "left"
            } else {
                "queued"
            }
            .into(),
            detail: place.left.clone().filter(|reason| !reason.is_empty()),
            link: Some(place.link.clone()),
            about: place
                .left
                .is_some()
                .then(|| About::Branch(pull.branch.clone())),
            commit: None,
        };
        keys.insert(branch_words(&pull.branch), built_in);
    }
    keys
}
