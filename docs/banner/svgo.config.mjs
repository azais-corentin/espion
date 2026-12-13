// svgo settings for the banner's vector art and glyph outlines (compose.py):
// precision is passed via `-p`, IDs are kept for `<use>`, styles become attributes.
export default {
  plugins: [
    { name: "preset-default", params: { overrides: { convertShapeToPath: false, cleanupIds: false } } },
    "convertStyleToAttrs",
  ],
};
