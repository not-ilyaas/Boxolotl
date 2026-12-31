// Runs before the first paint, so the window never flashes in the wrong theme.
// Until someone chooses, Boxolotl opens in the theme the Mac uses.
document.documentElement.dataset.theme = localStorage.getItem('theme')
  || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
