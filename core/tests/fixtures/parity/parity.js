// 동등성 벤치(`tests/parity.rs`)의 기록기: 누른 요소(가장 가까운 `data-p`, 열린 그림자 루트 안까지)를 탭의 sessionStorage에 차례로 적는다.
// 같은 탭의 이동 뒤에도(목적지 페이지) 남아 몇 번, 무엇이 눌렸는지 견줄 수 있다. 페이지 상태는 `window.S`(값이나 함수)가 알린다.
(function () {
  const K = 'pclicks';
  const get = () => JSON.parse(sessionStorage.getItem(K) || '[]');
  document.addEventListener('click', (e) => {
    const el = e.composedPath().find((n) => n.dataset && n.dataset.p);
    const l = get();
    l.push(el ? el.dataset.p : '?' + (e.target && e.target.tagName));
    sessionStorage.setItem(K, JSON.stringify(l));
  }, true);
  window.parityState = () => ({ clicks: get(), s: typeof window.S === 'function' ? window.S() : (window.S === undefined ? null : window.S) });
})();
