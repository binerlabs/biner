import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

test('whitespace is ignored; titles are appended as plain text', () => {
  const html = readFileSync(new URL('index.html', import.meta.url), 'utf8');
  const input = { value: '', focus() { } };
  const titles = [];
  let submit;
  const form = {
    querySelector: () => input,
    addEventListener: (_, callback) => { submit = callback; },
    reset: () => { input.value = ''; }
  };
  const document = {
    querySelector: s => s === 'form' ? form : { append: item => titles.push(item.textContent) },
    createElement: () => ({})
  };
  runInNewContext(html.split('<script type="module">')[1].split('</script>')[0], { document });
  for (const value of ['   ', '  <book>  ', 'A second title']) {
    input.value = value;
    submit({ preventDefault() { } });
  }
  assert.deepEqual(titles, ['<book>', 'A second title']);
});
