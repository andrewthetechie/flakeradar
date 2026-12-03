import { version } from "../package.json";

/** The release version of the running dashboard, from `frontend/package.json`,
 *  which `scripts/version.mjs` keeps equal to the workspace version. */
export const APP_VERSION: string = version;
