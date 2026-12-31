# Tells the compiler what Settings > About shows. For `source`, by the build
# scripts. BOXOLOTL_TEST can hold the number of a test version.
BOXOLOTL_COMMIT=$(git -c safe.directory='*' rev-parse --short HEAD 2>/dev/null || true)
if [ -n "$BOXOLOTL_COMMIT" ] && [ -n "$(git -c safe.directory='*' status --porcelain)" ]; then
  BOXOLOTL_COMMIT="$BOXOLOTL_COMMIT+"
fi
BOXOLOTL_BUILT=$(date +%s)
BOXOLOTL_COMPILER=$(rustc --version | cut -d' ' -f1-2)
export BOXOLOTL_COMMIT BOXOLOTL_BUILT BOXOLOTL_COMPILER BOXOLOTL_TEST="${BOXOLOTL_TEST:-}"
