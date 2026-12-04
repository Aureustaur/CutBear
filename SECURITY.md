# Security Policy

## Supported Versions

Security fixes are applied to the latest CutBear release.

## Reporting a Vulnerability

Report suspected vulnerabilities privately through
[GitHub Security Advisories](https://github.com/morganlowe/CutBear/security/advisories/new).

Include the affected version, platform, a description of the issue, and a
minimal reproduction if possible. Do not open a public issue for a suspected
vulnerability.

## Scope

CutBear is local-first. It has no account system, telemetry, update service, or
cloud API. The highest-risk surfaces are:

- RPSD, PSD, SVG, PDF, DXF, and image parsers.
- Serial, TCP, CUPS, and protocol-file transports.
- Archive extraction and file-writing paths.

Only send plotter jobs to devices and addresses you control.
