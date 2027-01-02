// zeesm website: small touches of motion and interaction. Everything on the pages
// still reads correctly without this file; people who prefer less motion get no animation.
(() => {
  const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
  const onVisible = (elements, callback, threshold = 0.15) => {
    if (!('IntersectionObserver' in window)) { elements.forEach(callback); return; }
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        if (entry.isIntersecting) { observer.unobserve(entry.target); callback(entry.target); }
      }
    }, {threshold, rootMargin: '0px 0px -40px 0px'});
    elements.forEach(element => observer.observe(element));
  };

  // Gentle reveal while scrolling, staggered within a row of cards.
  const revealable = $$('.section-head, .stat, .card, .feature > *, .gallery figure, .diagram, .callout, .table-wrap, .demo, .page-intro .wrap > *');
  const chosen = revealable.filter(element => !revealable.some(other => other !== element && other.contains(element)));
  chosen.forEach(element => {
    element.classList.add('reveal');
    const siblings = [...element.parentElement.children].filter(child => chosen.includes(child));
    element.style.setProperty('--d', `${Math.min(siblings.indexOf(element), 5) * 0.08}s`);
  });
  onVisible(chosen, element => element.classList.add('in'), 0);
  onVisible($$('.chart'), element => element.classList.add('in'), 0.3);

  // Numbers count up when they come into view.
  onVisible($$('[data-count]'), element => {
    const target = Number(element.dataset.count), decimals = (element.dataset.count.split('.')[1] || '').length;
    if (still) { element.textContent = target.toFixed(decimals); return; }
    const start = performance.now(), duration = 1200;
    const step = now => {
      const t = Math.min(1, (now - start) / duration), eased = 1 - Math.pow(1 - t, 3);
      element.textContent = (target * eased).toFixed(decimals);
      if (t < 1) requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }, 0.6);

  // Click a screenshot or diagram to see it full size.
  const images = $$('.frame img, .diagram > img, .chan-wrap > img');
  if (images.length && 'HTMLDialogElement' in window) {
    const dialog = document.createElement('dialog');
    dialog.className = 'lightbox';
    dialog.innerHTML = '<button class="close" type="button" aria-label="Close">×</button><img alt=""><p></p>';
    document.body.append(dialog);
    const [close, big, caption] = [dialog.querySelector('.close'), dialog.querySelector('img'), dialog.querySelector('p')];
    images.forEach(image => {
      image.classList.add('zoomable');
      image.tabIndex = 0;
      image.setAttribute('role', 'button');
      image.setAttribute('aria-label', `Enlarge: ${image.alt}`);
      const open = () => {
        big.src = image.currentSrc || image.src;
        big.alt = image.alt;
        caption.textContent = image.closest('figure')?.querySelector('figcaption')?.textContent || '';
        dialog.showModal();
      };
      image.addEventListener('click', open);
      image.addEventListener('keydown', event => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); open(); } });
    });
    close.addEventListener('click', () => dialog.close());
    dialog.addEventListener('click', event => { if (event.target === dialog) dialog.close(); });
  }

  // Back to the top.
  const top = document.createElement('button');
  top.className = 'to-top';
  top.type = 'button';
  top.setAttribute('aria-label', 'Back to the top');
  top.textContent = '↑';
  document.body.append(top);
  top.addEventListener('click', () => window.scrollTo({top: 0, behavior: still ? 'auto' : 'smooth'}));
  const toggleTop = () => top.classList.toggle('show', window.scrollY > 900);
  window.addEventListener('scroll', toggleTop, {passive: true});
  toggleTop();

  // The page's chip menu follows the section being read.
  const toc = document.querySelector('.toc');
  if (toc && 'IntersectionObserver' in window) {
    const links = $$('a[href^="#"]', toc);
    const sections = links.map(link => document.getElementById(link.getAttribute('href').slice(1))).filter(Boolean);
    const observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        links.forEach(link => {
          const active = link.getAttribute('href') === `#${entry.target.id}`;
          link.classList.toggle('active', active);
          if (active) toc.scrollTo({left: Math.max(0, link.offsetLeft - toc.offsetLeft - 24), behavior: still ? 'auto' : 'smooth'});
        });
      }
    }, {rootMargin: '-35% 0px -60% 0px'});
    sections.forEach(section => observer.observe(section));
  }


  // Channel explorer: where a Zigbee channel sits next to Wi-Fi channels 1, 6 and 11.
  const explorer = document.querySelector('[data-channel-explorer]');
  if (explorer) {
    const marker = explorer.querySelector('.chan-marker'), out = explorer.querySelector('.chan-out');
    const wifi = [[1, 2412], [6, 2437], [11, 2462]];
    const buttons = $$('.channels button', explorer);
    const describe = channel => {
      const mhz = 2405 + 5 * (channel - 11);
      const overlaps = wifi.filter(([, centre]) => Math.abs(mhz - centre) < 12).map(([number]) => number);
      if (overlaps.length) return `Channel ${channel} is at ${mhz} MHz. It overlaps Wi-Fi channel ${overlaps[0]}, so a busy Wi-Fi network there can drown it out.`;
      const below = wifi.filter(([, centre]) => centre < mhz).pop(), above = wifi.find(([, centre]) => centre > mhz);
      const place = above ? `between Wi-Fi channels ${below[0]} and ${above[0]}` : `above Wi-Fi channel ${below[0]}`;
      return `Channel ${channel} is at ${mhz} MHz, ${place}. That's why it is often quieter.`;
    };
    buttons.forEach(button => button.addEventListener('click', () => {
      const channel = Number(button.dataset.channel), mhz = 2405 + 5 * (channel - 11);
      buttons.forEach(other => other.setAttribute('aria-pressed', String(other === button)));
      // Same scale as the drawing: x = 40 + (MHz - 2400) * 10 on a 960-wide picture.
      marker.style.left = `${((40 + (mhz - 2400) * 10) / 960) * 100}%`;
      marker.classList.add('show');
      out.textContent = describe(channel);
    }));
  }

  // Backup coordinator demo: a sped-up version of a takeover and a move back.
  const demo = document.querySelector('[data-backup-demo]');
  if (demo) {
    const parts = name => demo.querySelector(`[data-part="${name}"]`);
    const [main, backup, status, timer] = ['main', 'backup', 'status', 'timer'].map(parts);
    const air = [parts('air1'), parts('air2')], wire = [parts('wire1'), parts('wire2')];
    const button = action => demo.querySelector(`[data-action="${action}"]`);
    let pending = 0;
    const set = (coordinator, state, label) => {
      coordinator.classList.remove('on', 'down', 'quiet');
      if (state) coordinator.classList.add(state);
      coordinator.querySelector('small').textContent = label;
    };
    const live = row => {
      air.forEach((line, index) => line.classList.toggle('live', index === row));
      wire.forEach((line, index) => line.classList.toggle('live', index === row));
    };
    const enable = (...actions) => ['fail', 'return', 'back'].forEach(action => { button(action).disabled = !actions.includes(action); });
    const reset = () => {
      clearTimeout(pending);
      set(main, 'on', 'Running the network');
      set(backup, '', 'Waiting, ready to step in');
      live(0);
      timer.classList.remove('run');
      status.textContent = 'Everything normal. The network runs on the main coordinator, and zeesm keeps snapshots of it.';
      enable('fail');
    };
    button('fail').addEventListener('click', () => {
      set(main, 'down', 'Not answering');
      live(-1);
      enable();
      status.textContent = 'The main coordinator stopped answering. zeesm keeps trying to reconnect for the time you chose…';
      timer.classList.remove('run');
      void timer.offsetWidth;
      timer.classList.add('run');
      pending = setTimeout(() => {
        set(backup, 'on', 'Running the same network');
        live(1);
        status.textContent = 'The backup took over from the latest snapshot. Same network, same devices, and the lights keep working.';
        enable('return');
      }, still ? 0 : 2700);
    });
    button('return').addEventListener('click', () => {
      set(main, 'quiet', 'Back, kept quiet');
      status.textContent = 'The main coordinator is back. zeesm keeps it quiet, so the network never runs on two radios at once.';
      enable('back');
    });
    button('back').addEventListener('click', () => {
      set(main, 'on', 'Running the network');
      set(backup, '', 'Waiting, ready to step in');
      live(0);
      timer.classList.remove('run');
      status.textContent = 'You moved the network back. The backup is ready to step in again.';
      enable('fail');
    });
    button('reset').addEventListener('click', reset);
    reset();
  }

  // Example AI assistant conversation, played once when it comes into view.
  onVisible($$('[data-chat]'), chat => {
    const bubbles = $$('.bubble', chat);
    if (still) { bubbles.forEach(bubble => bubble.classList.add('show')); return; }
    let delay = 200;
    bubbles.forEach(bubble => {
      const text = bubble.querySelector('span'), full = text ? text.textContent : '';
      setTimeout(() => {
        bubble.classList.add('show');
        if (bubble.classList.contains('bot') && text) {
          text.innerHTML = '<span class="typing" aria-hidden="true"><i></i><i></i><i></i></span>';
          setTimeout(() => { text.textContent = full; }, 900);
        }
      }, delay);
      delay += bubble.classList.contains('bot') ? 1900 : 900;
    });
  }, 0.4);
})();
