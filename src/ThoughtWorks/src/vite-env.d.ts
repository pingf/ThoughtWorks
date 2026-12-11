/// <reference types="vite/client" />

declare module "virtual:dishui-themes" {
  const themes: readonly import("./platform/dishuiThemes").DishuiTheme[];
  export default themes;
}

declare module "virtual:mdx-guest-bundle" {
  const bundleCode: string;
  export default bundleCode;
}
