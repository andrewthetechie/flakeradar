// The forced password change (issue 430, story 21): while
// must_change_password is set, every other API answer is
// 403 password_change_required, so the shell renders this gate instead of
// whatever page was asked for. Nothing of the dashboard is mounted, and no
// dashboard request is made, until the password changes.
import { Centered } from "./Root";
import { useAuth } from "./AuthContext";
import { ChangePasswordForm } from "./ChangePasswordForm";

export function ChangePasswordGate() {
  const { refresh } = useAuth();
  return (
    <Centered>
      <main>
        <h1 tabIndex={-1} className="text-base font-semibold">
          Choose your own password
        </h1>
        <p className="mt-2 text-sm text-text-2">
          Your password was set by an admin, and you must replace it before FlakeRadar shows
          anything else. Nothing else can be requested until you do.
        </p>
        <div className="mt-4 rounded-lg border border-line bg-surface px-4 py-4">
          <ChangePasswordForm onSaved={refresh} />
        </div>
      </main>
    </Centered>
  );
}
