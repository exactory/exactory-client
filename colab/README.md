# Colab compute backend

The Rust CLI runs new admitted workloads locally. For example, after
admitting and binding a local run, use
`exactory lab run code/program.py --admission run-001 --backend local`.
A new launch with `--backend colab` fails with `unsupported_local_backend`.
Never change an admission's backend to retry it.

The notebook is a separate compute-only runner for compatible jobs already
staged in a shared Google Drive folder. It watches for READY under
`jobs/<job_id>/`, runs the script on the selected runtime and writes DONE
under `results/<job_id>/`. Ideation, writing and review stay on your machine.

## Setup, once

1. Install Google Drive for Desktop, so a Drive folder mirrors to your disk.
2. Open `colab_runner.ipynb` in Colab, pick a GPU runtime, run the cell, and
   approve the Drive mount. It creates and serves `My Drive/exactory-colab`.
3. Export the local mirror path before starting the CLI.

   ```
   export EXACTORY_LAB_COLAB_DIR="$HOME/Google Drive/My Drive/exactory-colab"
   ```

Use `exactory lab colab-status` to check heartbeat freshness.
`exactory lab colab-serve` runs a local worker for the configured directory.
It can execute pending jobs. Use a separate test directory and
`exactory lab colab-serve --dir DIR --once` for a single test scan.
Set the polling interval with `--poll SECONDS` or `EXACTORY_LAB_COLAB_POLL`.
