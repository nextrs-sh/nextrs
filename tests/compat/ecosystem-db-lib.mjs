// Pure helpers of tests/compat/ecosystem-db.mjs, kept apart so they can be
// tested without databases: node --test tests/compat/ecosystem-db-lib.test.mjs

/**
 * Whether two sets of server-side connection counts are the same: the same
 * connection names (the stable identifier each client sets:
 * `ecodb.<package>.<scope>.<isolate>`), each with the same count. The order
 * of the entries does not matter (it is the order in which the database
 * returned its grouped rows, which can change between two queries). A name
 * absent from one side counts as 0 connections, as the databases report
 * only names that have some, so a connection that is missing, extra or
 * renamed, or a count that changed, makes them differ.
 */
export function sameConnectionCounts(before, after) {
  const names = new Set([...Object.keys(before), ...Object.keys(after)]);
  for (const name of names) {
    if ((before[name] ?? 0) !== (after[name] ?? 0)) return false;
  }
  return true;
}
