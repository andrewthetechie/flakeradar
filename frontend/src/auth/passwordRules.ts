// The one password policy, in the words the change-password form shows:
// at least 12 characters, with a letter, a digit and a special character
// (issue 430). The server enforces the same rules; the client checks first so
// the person sees which rule is unmet before anything is sent.

export interface PasswordRule {
  /** The sentence the form shows. */
  label: string;
  met: (password: string) => boolean;
}

export const PASSWORD_RULES: readonly PasswordRule[] = [
  { label: "At least 12 characters", met: (p) => p.length >= 12 },
  // Unicode letters and digits: the server accepts é, Ñ, え, ٣ — the client
  // must not reject what the server accepts.
  { label: "Contains a letter", met: (p) => /\p{L}/u.test(p) },
  { label: "Contains a digit", met: (p) => /\p{N}/u.test(p) },
  // Anything that is not a letter, a digit or whitespace counts as special —
  // the same set the backend's rule reads.
  { label: "Contains a special character", met: (p) => /[^\p{L}\p{N}\s]/u.test(p) },
];

/** True when every rule is met, i.e. the form may submit. */
export function passwordValid(password: string): boolean {
  return PASSWORD_RULES.every((rule) => rule.met(password));
}
