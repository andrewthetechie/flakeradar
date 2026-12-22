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
  { label: "Contains a letter", met: (p) => /[a-zA-Z]/.test(p) },
  { label: "Contains a digit", met: (p) => /\d/.test(p) },
  // Anything that is not a letter, a digit or whitespace counts as special —
  // the same set the backend's rule reads.
  { label: "Contains a special character", met: (p) => /[^a-zA-Z0-9\s]/.test(p) },
];

/** True when every rule is met, i.e. the form may submit. */
export function passwordValid(password: string): boolean {
  return PASSWORD_RULES.every((rule) => rule.met(password));
}
