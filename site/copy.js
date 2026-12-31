// The button next to the command. Without this script, the command is still there to select.
const button = document.querySelector('.command button');
button.hidden = false;
button.onclick = async () => {
  const text = document.querySelector('.command code');
  try {
    await navigator.clipboard.writeText(text.textContent);
    button.textContent = 'Copied';
  } catch {
    getSelection().selectAllChildren(text);
    button.textContent = 'Press ⌘C';
  }
  setTimeout(() => { button.textContent = 'Copy'; }, 2000);
};
// A link to an answer opens it.
const open = () => { const d = document.getElementById(location.hash.slice(1)); if (d?.matches('details')) { d.open = true; d.scrollIntoView(); } };
addEventListener('hashchange', open);
open();
