// The ALTCHA widget is a custom element without React 19 typings of its own
// that we can reach (the package declares a global JSX namespace, which React
// 19 no longer reads), so the one element the app renders is declared here.
import type { DetailedHTMLProps, HTMLAttributes } from "react";

type AltchaAttributes = DetailedHTMLProps<HTMLAttributes<HTMLElement>, HTMLElement> & {
  challenge?: string;
  auto?: "off" | "onfocus" | "onload" | "onsubmit";
  name?: string;
};

declare module "react" {
  namespace JSX {
    interface IntrinsicElements {
      "altcha-widget": AltchaAttributes;
    }
  }
}
