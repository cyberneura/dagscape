// Prerender an empty shell so that build/licenses.html exists for the Tauri window
// (WebviewUrl::App("licenses")) to open. SSR is turned off in the root layout
export const prerender = true;
