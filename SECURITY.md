# Reporting a security issue

If you find a way to bypass a permission check, expose private data or run a command without the expected approval, please report it privately. The same goes for other suspected security issues.

On the epiCradle repository’s **Security** tab, choose **Report a vulnerability** if available. See [GitHub’s private reporting guide](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/report-privately). If that option is unavailable, open an issue asking for a private contact channel. Leave the technical details out of the public issue and any pull request.

A useful private report includes the epiCradle version or commit, operating system, sandbox provider, relevant trust settings, expected behavior and the result you observed. A small disposable project with synthetic data makes a good reproduction. Omit API keys, dashboard links, real conversations, personal paths and customer code.

## Before sharing diagnostics

Review logs, screenshots and session exports for sensitive data. If a credential was disclosed, revoke or rotate it at its source. For the provider trust model, isolation checks and deployment limits, see the [sandbox guide](docs/SANDBOX.md), [provider guide](docs/PROVIDERS.md) and [operations guide](docs/OPERATIONS.md).
