# Security policy

fzpm runs package-manager commands, some of them through sudo, and reads
package names and package information that come from repositories. Reports
of ways to turn that into access the user did not ask for are welcome.

## Supported versions

Security fixes are published for the latest released version, as a patch
release. Older versions are not patched separately; the fix is to install the
release that contains it.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting: open the repository's
**Security** tab and choose **Report a vulnerability**. The report is visible
only to the repository administrators and stays private until a fix is
released. Please do not open a public issue or pull request for a security
problem.

Include the affected version, the steps to reproduce the problem, and what a
person could gain from it. Say so if the problem is already public.

## What to report

Reports that fit fzpm include:

- package names, cache entries or package-manager output reaching a shell or
  a command line unescaped;
- a package-manager command running with sudo that the user did not select;
- files outside fzpm's cache directory and picker session files being read,
  overwritten or deleted.

Reports that belong elsewhere:

- Problems in a package manager, an AUR helper, fzf, sudo or a distribution's
  repositories belong to the project that maintains them.
- A user's own configuration is not a vulnerability. fzpm runs the executables
  and paths named by its `FZPM_*` environment variables and follows each
  package manager's configuration.
- The contents of a package. fzpm shows package names and the package
  manager's own information; what an installed package does is the
  responsibility of its authors and repository.
