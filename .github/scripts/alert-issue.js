// Opens or updates one GitHub issue per alert label, and assigns it to the
// users in the ALERT_ASSIGNEES repository variable so they get an email.
module.exports = async ({ github, context, core }, { label, title, body, notify = true }) => {
  const { owner, repo } = context.repo;
  const assignees = (process.env.ALERT_ASSIGNEES || "")
    .split(",")
    .map((a) => a.trim())
    .filter(Boolean);

  try {
    await github.rest.issues.createLabel({ owner, repo, name: label, color: "d93f0b" });
  } catch (e) {
    if (e.status !== 422) throw e;
  }

  const { data: open } = await github.rest.issues.listForRepo({
    owner, repo, state: "open", labels: label, per_page: 1,
  });

  if (!body) {
    if (open.length) {
      await github.rest.issues.createComment({
        owner, repo, issue_number: open[0].number,
        body: "Nothing to report any more, closing.",
      });
      await github.rest.issues.update({ owner, repo, issue_number: open[0].number, state: "closed" });
    }
    return;
  }

  if (!open.length) {
    const { data: issue } = await github.rest.issues.create({
      owner, repo, title, body, labels: [label],
      assignees: notify ? assignees : [],
    });
    core.notice(`Opened #${issue.number}`);
    return;
  }

  const issue = open[0];
  if (issue.body === body) return;
  await github.rest.issues.update({ owner, repo, issue_number: issue.number, title, body });
  if (notify) {
    await github.rest.issues.addAssignees({ owner, repo, issue_number: issue.number, assignees });
    await github.rest.issues.createComment({
      owner, repo, issue_number: issue.number,
      body: `Updated: ${title}${assignees.length ? `\n\ncc ${assignees.map((a) => "@" + a).join(" ")}` : ""}`,
    });
  }
  core.notice(`Updated #${issue.number}`);
};
