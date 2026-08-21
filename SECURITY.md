# Security Policy

## Supported version

foreman-cli is currently an early `0.1.x` project. Security fixes are applied to
the latest commit on `main`; older snapshots are not maintained separately.

## Reporting a vulnerability

Please do not disclose a suspected vulnerability in a public issue. Use
GitHub's private vulnerability-reporting or draft security-advisory flow for
this repository. If that option is unavailable, contact the repository owner
through the NeuralDrifter GitHub profile before sharing exploit details.

Include:

- The affected commit or version.
- The security boundary involved.
- Reproduction steps with secrets and personal data removed.
- The practical impact and any known workaround.

You should receive an acknowledgement within seven days. Please allow time to
verify and prepare a fix before public disclosure.

## Important boundaries

- Shell-on mode is intentionally unrestricted and is not a sandbox.
- No-Shell mode removes command execution but still permits approved in-process
  file mutations and still sends conversations to the configured model.
- Permission bypass allows tool mutations without individual confirmation.
- Installed remote skills remain untrusted external content even after review.

Reports that demonstrate a way around the implemented workspace confinement,
approval flow, No-Shell tool removal, remote-skill validation, or secret
handling are especially valuable.
