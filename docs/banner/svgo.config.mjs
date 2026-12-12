// svgo settings for the board's layer plots in the banner (compose.py): 0.01 mm coordinates,
// styles as attributes so that paths of one style merge.
export default {
  floatPrecision: 2,
  plugins: [{ name: "preset-default", params: { overrides: { convertShapeToPath: false } } }, "convertStyleToAttrs"],
};
