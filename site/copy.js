// The buttons next to the commands. Without this script, the commands are still there to select.
for (const box of document.querySelectorAll('.command')) {
  const text = box.querySelector('code');
  const button = box.querySelector('button') || box.appendChild(Object.assign(document.createElement('button'), { type: 'button', className: 'button', textContent: 'Copy' }));
  button.hidden = false;
  button.onclick = async () => {
    try {
      await navigator.clipboard.writeText(text.textContent);
      button.textContent = 'Copied';
    } catch {
      getSelection().selectAllChildren(text);
      button.textContent = 'Press ⌘C';
    }
    setTimeout(() => { button.textContent = 'Copy'; }, 2000);
  };
}
// A link to an answer opens it.
const open = () => { const d = document.getElementById(location.hash.slice(1)); if (d?.matches('details')) { d.open = true; d.scrollIntoView(); } };
addEventListener('hashchange', open);
open();
