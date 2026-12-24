//! A cloud container joins the workspace as its session starts, since no
//! one is there to approve a login.
use crate::{git_setup, runtime::Home, tracking};
use std::io::{self, Write};
use substate_client::remote::{Environment, Join, KEY_VARIABLE};

const NO_KEY: &str = "This looks like a cloud environment, but no working cloud key is present, so \
Substate can't join your workspace. Create one under Cloud agents at https://substate.dev/app/setup and \
follow https://substate.dev/docs#cloud to add it.";

pub(super) fn join() -> io::Result<()> {
    if crate::fixture_mode()? {
        return Ok(());
    }
    let Some(environment) = Environment::detect() else {
        return Ok(());
    };
    // Outside a worktree, start itself says what is wrong.
    let Ok((root, repository)) = git_setup::checkout() else {
        return Ok(());
    };
    let home = Home::base()?;
    home.outside(&root)?;
    if tracking::decision(&home, &repository)? == tracking::Decision::Ignored {
        return Ok(());
    }
    let warning = match substate_client::remote::join(home.path(), &repository, &environment) {
        Ok(Join::Joined) => {
            return writeln!(io::stdout(), "Joined your workspace with a cloud key.");
        }
        Ok(Join::Held | Join::Paired) => return Ok(()),
        Ok(Join::Moved) => return home.restart().map(|_| ()),
        Ok(Join::Refused) if environment.has_key() => {
            return Err(io::Error::other(format!(
                "Substate refused {KEY_VARIABLE}. It may be revoked or expired. Create a new key \
                 under Cloud agents at https://substate.dev/app/setup."
            )));
        }
        Ok(Join::Refused) => NO_KEY.to_owned(),
        Err(message) if environment.has_key() => return Err(io::Error::other(message)),
        Err(message) => format!(
            "This looks like a cloud environment, but Substate can't join your workspace: \
             {message}. Check that the environment allows substate.dev, then run substate start again."
        ),
    };
    // A repository nobody chose to track has no local session to fall back
    // on, so the reason is all there is to say.
    if tracking::decision(&home, &repository)? == tracking::Decision::Undecided {
        return Err(io::Error::other(warning));
    }
    // On stdout, which a SessionStart hook shows the agent.
    writeln!(io::stdout(), "{warning}")
}
