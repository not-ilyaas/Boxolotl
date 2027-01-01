// Puts the demo where the picture of the window is. Small screens, and browsers
// without scripts, follow the link to the demo's own page instead.
const picture = document.querySelector('.window picture');
picture.style.cursor = 'pointer';
picture.addEventListener('click', () => document.querySelector('.start').click());

for (const link of document.querySelectorAll('[data-try]')) {
  link.addEventListener('click', (e) => {
    const figure = document.querySelector('.window');
    if (e.metaKey || e.ctrlKey || e.shiftKey || figure.clientWidth < 760) return;
    e.preventDefault();
    let frame = figure.querySelector('iframe');
    if (!frame) {
      frame = document.createElement('iframe');
      frame.title = 'Demo of Boxolotl';
      frame.src = 'demo/';
      frame.addEventListener('load', () => frame.focus(), { once: true });
      figure.querySelector('picture').replaceWith(frame);
      figure.querySelector('.start').remove();
      const own = document.createElement('a');
      own.href = 'demo/';
      own.textContent = 'Open it on its own page';
      figure.querySelector('figcaption').append(' ', own);
    }
    frame.scrollIntoView({ block: 'center' });
  });
}
