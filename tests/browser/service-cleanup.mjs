// Preserve a failed native service installation for separately scoped inspection.
// Independent browser/Herdr fixture clients keep their existing teardown policy.
export function uninstallSuccessfulService(installed, failed, uninstall) {
  if (!installed || failed) return installed;
  uninstall();
  return false;
}
