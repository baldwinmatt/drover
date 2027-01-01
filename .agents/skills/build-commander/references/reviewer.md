# Reviewer brief

Give the reviewer this text, filled in.

> Review commit `<sha>` against `<integration branch>` in `<worktree>`. Ticket: `<ticket path>`. Change nothing. The repository's gates already passed on this commit: do not rerun them.
>
> 1. **Spec:** for each acceptance criterion or demo outcome in the ticket, run the code and quote what you saw. A criterion you could not run is unmet; say why. List changes the ticket did not ask for.
> 2. **Standards:** check the diff against the repository's agent instructions and the code around it, and look for bugs, data loss and security faults.
>
> A finding is important if it is an unmet acceptance criterion, a bug or regression, data loss, a security fault, or a change outside the ticket; anything else is minor.
>
> Report each finding as: important or minor, file and line, what is wrong, how you know. Do not report what you only suspect.
