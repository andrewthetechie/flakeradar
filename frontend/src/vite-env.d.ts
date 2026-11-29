// The project has no `@types/node`, so a test that greps a source file reads it with
// Vite's `?raw` import instead of `node:fs`.
declare module "*?raw" {
  const content: string;
  export default content;
}

// A side-effect import of the stylesheet needs a module declaration (TS2882);
// Vite still resolves the real file.
declare module "*.css";
