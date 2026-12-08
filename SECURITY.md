# Security Policy

## Scope

This repository hosts RMA's official plugin catalog (`.claude-plugin/marketplace.json`) and first-party plugins (`dictation`, `freebuff`, `worktrunk`), including the `freebuff-driver` and `worktrunk-plugin` Rust binaries.

Security-sensitive areas include:

- Command execution / argument injection in `worktrunk-plugin` (`wt` invocation and hook approval boundaries) and `freebuff-driver` (PTY/CLI handling).
- Power declarations (`powers` in `openremote.json` and `marketplace.json`) and manifest integrity.
- Release downloads and SHA-256 verification in `worktrunk/program/src/update.rs`.
- Secret handling and origin scoping in `dictation`.

## Reporting a vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report privately via one of:

1. **GitHub Private Vulnerability Reporting** on this repository (`Security` -> `Advisories` -> `Report a vulnerability`), or
2. **Email**: [moreweb@boratech.uk](mailto:moreweb@boratech.uk) with subject `Security report: RMA-plugins`.

Include a clear description, affected plugin/version, reproduction steps or proof of concept, and potential impact.

## Response timeline

- We aim to acknowledge reports within **3 business days**.
- We will coordinate fixes and disclosure timelines with the reporter before publishing an advisory.
