/** Remove credential-shaped data from untrusted annotation or comment text. */
export function redact(input: string) {
  let redactions = 0;
  let text = input
    // oxlint-disable-next-line no-control-regex -- Strip terminal escapes.
    .replace(/\u001b\[[0-?]*[ -/]*[@-~]/g, "")
    // oxlint-disable-next-line no-control-regex -- Strip terminal escapes.
    .replace(/\u001b\][^\u0007]*(?:\u0007|\u001b\\)/g, "")
    // oxlint-disable-next-line no-control-regex -- Strip terminal escapes.
    .replace(/\u001b[@-_]/g, "")
    // oxlint-disable-next-line no-control-regex -- Strip control characters.
    .replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/g, "");
  const replace = (pattern: RegExp, replacement: string | ((...args: any[]) => string)) => {
    text = text.replace(pattern, (...args: any[]) => {
      redactions++;
      return typeof replacement === "string"
        ? replacement
        : replacement(args[0], args[1], args[2], args[3]);
    });
  };
  replace(
    /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)/g,
    "[redacted]",
  );
  replace(
    /(authorization\s*:\s*)(?:(?:bearer|token|basic)\s+)?[^\r\n]+/gi,
    (match, prefix) => `${prefix}[redacted]`,
  );
  replace(/(?:gh[pousr]_[A-Za-z0-9_]+|github_pat_[A-Za-z0-9_]+)/g, "[redacted]");
  replace(/\bAKIA[0-9A-Z]{16}\b/g, "[redacted]");
  replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, "[redacted]");
  replace(/(https?:\/\/[^\s?#]+)(\?[^\s#"'<>]*)/gi, (match, base) => `${base}[redacted]`);
  replace(
    /[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?)+/g,
    "[redacted]",
  );
  replace(/[A-Za-z0-9+/]{32,}={0,2}/g, "[redacted]");
  return { text, redactions };
}
