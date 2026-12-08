# Security Policy

## Supported Versions

Only the latest release receives security patches.

| Version | Supported |
| ------- | --------- |
| 1.0.x   | Yes       |
| < 1.0   | No        |

## Reporting a Vulnerability

If you discover a security vulnerability in CutBear, do not open a public issue.

Report vulnerabilities privately via [GitHub Security Advisories](https://github.com/Aureustaur/CutBear/security/advisories/new).

### Scope

CutBear is completely local. It has no account system, telemetry, update service, or
cloud API. The highest-risk surfaces are:

- **Vector & document parsers**: RPSD, PSD, SVG, PDF, AI, DXF, EPS/PostScript, and raster trace paths (64 MiB import cap, path/point caps, and 20-second parser deadline).
- **Plotter transports**: Serial, TCP, CUPS, and protocol-file transports.
- **Loopback IPP endpoint**: Accepts only PDF, PostScript, and SVG jobs, caps requests at the import limit, and writes into the local spool. Keep bound to loopback (`127.0.0.1`); it has no authentication or remote access control.
- **Archive & atomic save handling**: Archive extraction, recovery snapshots, and file-writing paths.

Only send plotter jobs to devices and addresses you control.

### Triage Expectations

- Submissions will be acknowledged and triaged as quickly as possible.
- Verified fixes will be published with a release tag and a security advisory before details are made public.
- Please include the affected version, platform, a minimal reproducer, and any relevant crash output or file sample.
