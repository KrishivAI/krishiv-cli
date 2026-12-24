# Work with a project

The project commands `init`, `dev`, `plan`, `deploy` and `rollback` are part of the `krishiv` binary from engine
release 0.4.

Project support is a draft, and its file format and output may change. `dev` runs SQL tasks only, on local data.
`plan`, `deploy` and `rollback` need a platform that serves project deployments; platform release 0.1.0 does not.

## Create a project

```sh
krishiv init jobs sales
cd sales
```

`jobs` (the default template) is a small project with one job; `empty` has only the project file. The folder must be
empty (a `.git` folder is fine). The project is named after the folder, or with `--name`.

The `jobs` template holds:

- `krishiv.yaml`: the targets (`staging`, the default, and `prod`) and the resources: a schema, an input table, a
  compute `etl-small` and a job `daily_revenue` with the tasks `load` and `revenue`
- `sql/`: the statements of the two tasks
- `schema/`: the columns of the input table
- `data/workspace.sales.raw_orders/`: sample rows for local runs
- `.github/workflows/krishiv.yml`: plan on a pull request, deploy to `staging` on a push to `main`

## Run it on your machine

```sh
krishiv dev --once
```

This runs the job's tasks in order on the files under `data/` and prints the rows and time of each task. Without
`--once` it runs again whenever a file changes; Ctrl-C ends it. To run only some jobs, name them:

```sh
krishiv dev 'job/daily_*' --once
```

## Plan

Put your platform's address and workspaces in the `targets` of `krishiv.yaml`, then [sign in](login.md) to that
address. A token is only sent to the platform that issued it.

```sh
krishiv plan
krishiv plan -t prod --out plan.json
```

`plan` changes nothing on the target. It shows what a deploy would create, update or delete, and what was changed outside the
project. `--param NAME=VALUE` sets a parameter; `--json` prints JSON.

## Deploy

```sh
krishiv deploy
```

`deploy` shows the plan and asks before it goes ahead. With no terminal, or when `CI` or `KRISHIV_NO_INPUT` is set,
it asks nothing and needs `-y`:

```sh
krishiv deploy -t staging -y
```

To deploy a saved plan:

```sh
krishiv deploy -t prod --plan plan.json
```

It exits with 6 if the target has moved since the plan was made. `--plan` cannot be used with `--param`.

## Roll back

```sh
krishiv rollback
```

This goes back to the newest earlier deployment that ended well and differs from the current one, after showing the
plan. A rollback deletes no data. To pick one, give a deployment id or a version:

```sh
krishiv rollback -t prod --to 0123456789ab
```

`--run-as <IDENTITY>` sets the identity, `-y` skips the question, and `--json` prints JSON.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | done |
| 1 | failed, or the outcome of a deployment is not known |
| 2 | wrong usage, or an invalid `krishiv.yaml` |
| 3 | not run: you answered no, or a rate limit or quota |
| 4 | not signed in, or denied |
| 5 | not found, for example no such version to roll back to |
| 6 | conflict: the target moved, or a later change replaced the deployment |
