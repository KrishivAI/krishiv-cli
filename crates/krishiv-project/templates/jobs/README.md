# {{project}}

A Krishiv project: one SQL job that turns raw orders into daily revenue.

| Path | What it is |
|---|---|
| `krishiv.yaml` | The targets and everything the project owns |
| `sql/` | The job's tasks |
| `schema/` | The columns of the tables, one `name: type` line each |
| `data/` | Sample data for `krishiv dev`, one folder per table |
| `.github/workflows/krishiv.yml` | Plans a pull request, deploys `main` to staging |

1. `krishiv dev --once` runs the job on this machine, on the sample data.
2. Set the address and the workspaces of your platform in `krishiv.yaml`, then sign in with `krishiv login`.
3. `krishiv plan -t staging` shows what a deploy would change.
4. `krishiv deploy -t staging` applies it. `krishiv rollback -t staging` goes back to the version before.

The workflow signs in with two repository secrets: `KRISHIV_HOST` and `KRISHIV_TOKEN`. A pull request from a fork gets no
secrets, so it shows no plan.
