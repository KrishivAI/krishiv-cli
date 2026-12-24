# krishiv-project

Projects as code for the Krishiv platform: the `krishiv.yaml` model, the plan a target is changed by, and the
`krishiv init`, `dev`, `plan`, `deploy` and `rollback` commands. See the
[repository README](https://github.com/KrishivAI/krishiv-cli) for details.

**Draft.** The types are the proposed shapes. `dev` runs SQL tasks on local data only, and no platform serves the
deployment routes yet.

The `commands` feature (on by default) holds the command library for a binary built with clap. Turn it off to use
only the project model.

Licensed under the Apache License, Version 2.0.
