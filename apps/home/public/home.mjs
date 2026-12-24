const rounds = [
  { target: 'lilac', choices: ['amber', 'lilac', 'mint'] },
  { target: 'sky', choices: ['sky', 'mint', 'rose'] },
  { target: 'amber', choices: ['rose', 'lilac', 'amber'] },
];

const target = document.getElementById('target');
const round = document.getElementById('round');
const status = document.getElementById('game-status');
const restart = document.getElementById('game-reset');
const buttons = [...document.querySelectorAll('[data-choice]')];
let stage = 0;
let score = 0;
let advancing = null;

function render() {
  const current = rounds[stage];
  target.dataset.color = current.target;
  target.setAttribute('aria-label', 'Target color: ' + current.target);
  round.textContent = String(stage + 1).padStart(2, '0') + ' / 03';
  buttons.forEach((button, index) => {
    const color = current.choices[index];
    button.dataset.color = color;
    button.setAttribute('aria-label', color[0].toUpperCase() + color.slice(1));
    button.textContent = '';
    delete button.dataset.result;
    button.disabled = false;
  });
}

function choose(button) {
  if (advancing !== null || stage === rounds.length || button.disabled) return;
  const matched = button.dataset.color === rounds[stage].target;
  if (matched) score += 1;
  button.dataset.result = matched ? 'right' : 'wrong';
  button.textContent = matched ? '✓' : '×';
  buttons.forEach(choice => choice.setAttribute('aria-disabled', 'true'));
  stage += 1;
  if (stage === rounds.length) {
    status.textContent = score + '/3 matched.';
    restart.hidden = false;
    return;
  }
  status.textContent = matched ? 'Matched. Next color coming up.' : 'Not quite. Next color coming up.';
  advancing = setTimeout(() => {
    advancing = null;
    buttons.forEach(choice => choice.removeAttribute('aria-disabled'));
    render();
  }, 500);
}

buttons.forEach(button => button.addEventListener('click', () => choose(button)));
restart.addEventListener('click', () => {
  stage = 0;
  score = 0;
  status.textContent = 'Three rounds. No sign-in.';
  buttons.forEach(choice => choice.removeAttribute('aria-disabled'));
  render();
  buttons[0].focus();
  restart.hidden = true;
});
render();
