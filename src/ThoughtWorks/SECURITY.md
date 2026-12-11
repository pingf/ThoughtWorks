# Security policy

## Reporting a vulnerability

Please do not report security problems in public issues, pull requests or discussions.

Report them privately through GitHub:
[Report a vulnerability](https://github.com/pingf/ThoughtWorks/security/advisories/new)
(repository **Security** tab → **Report a vulnerability**). Only the maintainers can see
the report.

Include what you can of:

- the commit you built from, your platform, and whether remote development
  (`thoughtworks-server`), plugins or the local model gateway are involved;
- steps to reproduce, or a proof of concept;
- the impact you expect, and any fix you suggest.

We will acknowledge the report, keep you updated in the advisory, and agree on a
disclosure date with you. The advisory is published once the fix is available.

## Supported versions

ThoughtWorks has no published releases yet. Security fixes land on the `main` branch.
Please check that the problem still occurs on the latest `main` before reporting.

Problems in upstream [OpenIDEA](https://github.com/l0ng-ai/openidea) code that also
affect OpenIDEA should be reported to that project as well, following its own policy.
