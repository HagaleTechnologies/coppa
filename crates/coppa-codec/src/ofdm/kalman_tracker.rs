//! Delay-domain Kalman tracker + lag-2 fixed-lag (RTS) smoother.
//!
//! Phase 2 Task 7: replaces the naive "independently re-fit the delay-domain model
//! from each estimation window" approach with a stateful AR(1) Kalman filter that
//! carries the tap estimate (and its uncertainty) across windows within a frame.
//!
//! # Why this exists
//!
//! Task 1 (`delay_domain.rs`) fits `L` delay-domain taps per estimation window from
//! pooled pilot observations, but reused a single frame-global `coarse_delay` for
//! every window. Real HF channels have non-zero Doppler spread, so the channel
//! genuinely drifts over a frame's duration; a bare independent re-fit per window
//! either ignores that drift (Task 1's shipped behavior: monotonic degradation
//! across a frame) or, if re-derived independently per window, lets an occasional
//! low-SNR window produce a wildly wrong LOCAL estimate that corrupts the
//! soft-decision noise variance fed to the LDPC decoder (Task 1's rejected fix: raw
//! per-window re-estimation net-regressed FER despite improving hard-decision BER).
//!
//! A Kalman filter fixes this properly: instead of treating each window as an
//! independent measurement, it's a noisy observation of a *smoothly evolving*
//! process. The process model (an AR(1) prior tying `h_t` to `h_{t-1}`) prevents any
//! single bad window from swinging the tracked state far from where the surrounding
//! (well-conditioned) windows say it should be — exactly the property the rejected
//! per-window re-fit lacked.
//!
//! # Model
//!
//! - **State**: `L` complex delay-domain taps `h = [h_0, .., h_{L-1}]` — the same
//!   basis [`super::delay_domain::DelayDomainEstimator`] fits (`H(k) = Σ_ℓ
//!   h_ℓ·τ(k,ℓ)`, `τ(k,ℓ) = exp(-j2πkℓ/nc)`).
//! - **Transition (AR(1))**: `h_t = a·h_{t-1} + w_t`, `w_t ~ CN(0, Q)`, `Q` diagonal.
//!   `a = exp(-2·(π·σ_D·T_s)²)` is the standard Gauss-Markov (AR(1)) approximation to
//!   a Gaussian-Doppler-PSD process's one-step autocorrelation — see
//!   [`ar1_coefficient`]'s doc for where this exact functional form is verified
//!   against `coppa-channel`'s own fading-process autocorrelation test.
//! - **Process noise**: `Q_ℓ = (1-a²)·|h_probe_ℓ|²` — the steady-state-variance
//!   preserving choice: for `h_t = a·h_{t-1}+w_t`, the stationary variance is
//!   `σ²_h = Q/(1-a²)`; setting `Q=(1-a²)·σ²_h` with `σ²_h = |h_probe_ℓ|²` (the
//!   frame's initial per-tap power estimate) makes the AR(1) process's steady-state
//!   variance match the probe's observed tap powers, so the filter neither collapses
//!   to zero uncertainty nor blows up over a long frame.
//! - **Observation**: at each step, `z_t = B_t·h_t + v_t` where `B_t`'s rows are the
//!   `(carrier_index, H_observed, weight)` pilot triples for that step. `v_t`'s
//!   covariance is diagonal, `R_kk = σ_v²/w_k` (`σ_v²` a single frame-global noise
//!   floor derived once from the probe fit's own residual — see
//!   `KalmanLagSmoother::new`'s doc for why a fixed-per-frame value, not a
//!   per-window re-estimate, is used: re-deriving noise scale per window was
//!   exactly the mechanism that corrupted Task 1's rejected per-window re-fit).
//! - **Recursion**: standard complex Kalman filter, implemented via the same
//!   information-form (normal-equations) linear algebra
//!   `super::delay_domain::solve_ridge` uses (`L≤8`, so direct Gaussian
//!   elimination/LU is exact and cheap) — predict: `h_pred=a·h_prev`,
//!   `P_pred=a²·P_prev+Q`; update: MAP combination of the Gaussian prior
//!   `N(h_pred,P_pred)` with the weighted-least-squares observation likelihood,
//!   `(P_pred⁻¹ + BᴴWB)·h_post = P_pred⁻¹·h_pred + BᴴWz`, `P_post = (P_pred⁻¹+BᴴWB)⁻¹`.
//! - **Lag-2 fixed-lag smoothing**: the state used to equalize window `t` is not the
//!   raw causal filter output at `t`, but a standard RTS (Rauch-Tung-Striebel)
//!   backward pass using exactly 2 steps of hindsight (`t+1`, `t+2`) — see
//!   [`KalmanLagSmoother::smoothed`].
//!
//! # What counts as "one step", and why observations are RAW per-symbol pilots
//! (not the ±2-symbol pooled window)
//!
//! One Kalman step = one OFDM symbol (`coppa_modem.rs`'s per-symbol estimation
//! loop), i.e. `T_s = (fft_size+cp_samples)/sample_rate` (≈26.25 ms for
//! `hf_standard`). Each step's *observation* is that symbol's OWN raw pilot set
//! (weight 1 per pilot) — NOT Task 1's ±2-symbol boxcar pool.
//!
//! An earlier version of this fed each step the ±2-symbol POOLED window instead
//! (reusing Task 1's `pool_pilots` directly, as the plan's "reuse that
//! function/logic" guidance suggested). That was measured to be WRONG: consecutive
//! steps' pooled windows overlap by up to 4 of 5 symbols, so the same raw pilot
//! samples get re-submitted as "new" evidence to up to 5 consecutive `advance()`
//! calls. A recursive Bayesian filter has no way to know this evidence is
//! redundant, and with `a` close to 1 (little forgetting) the posterior confidence
//! compounds far beyond what the genuinely independent information content
//! justifies. This was root-caused directly (Task 7 investigation,
//! `estimator_diagnosis` with temporary per-window debug instrumentation): the
//! pooled-window version's `noise_at()` came out ~100-100,000x smaller than Task
//! 1's comparable per-window residual, its tracked `h_at(k)` DIVERGED (grew
//! unboundedly across a frame) instead of tracking the true channel, and the full
//! bench gate showed `watterson-moderate`/level 2 never clearing 10% FER anywhere
//! in -6..30 dB — worse than both the pre-Task-1 baseline (18 dB) and Task 1's own
//! regressed result (24 dB). A controlled synthetic check (independent,
//! non-overlapping observations of a genuinely static channel — see
//! `recursion_converges_correctly_for_independent_observations_of_a_static_channel`
//! below) confirmed the core predict/update/RTS-smooth recursion itself converges
//! correctly, isolating the bug to the overlapping-observation over-counting, not
//! the recursion math. Feeding raw per-symbol pilots makes consecutive steps'
//! observations genuinely independent, so the Kalman recursion's own temporal
//! accumulation (governed by `a`/`Q`) is the ONLY source of cross-symbol pooling —
//! not stacked on top of a second, overlapping pooling layer. See
//! [`DEFAULT_SIGMA_D_HZ`]'s doc for the resulting (empirically re-tuned) `a`.
use num_complex::Complex32;

use super::delay_domain::tau_basis;

/// [`tau_basis`] behind a call the optimizer cannot inline, so every `sin`/`cos`
/// the tracker evaluates is one scalar call whatever loop it sits in.
///
/// On aarch64-apple-darwin, LLVM vectorizes an inlined `tau_basis` loop into
/// `llvm.sin`/`llvm.cos` on `<4 x float>` and lowers that to one
/// `__sincosf_stret` call per lane, passing lane 0 in a vector register that
/// still holds the other lanes. In the test build, the fixed-array tracker's
/// `update` loop ran 4 lanes wide while the `Vec` copy's ran its scalar
/// remainder for every tap count up to 8, and on PR #374's macOS job their
/// smoothed taps ended 2 ULP apart. The same test passed bit for bit on x86-64
/// and on aarch64 Linux under qemu, where the libcall is glibc's `sincosf`.
/// Every other tracker operation is plain IEEE arithmetic in source order, so
/// making every basis evaluation this one scalar call makes the result
/// independent of how a caller's loop was compiled.
#[inline(never)]
fn tau(nc: usize, k: usize, ell: usize) -> Complex32 {
    tau_basis(nc, k, ell)
}

/// Gaussian-Doppler power-PSD sigma (Hz) used to derive the AR(1) coefficient `a`
/// (see [`ar1_coefficient`]). A single fixed constant, not a per-preset lookup.
///
/// # This is an EMPIRICALLY CALIBRATED value, not Watterson-Moderate's literal
/// # physical Doppler spread — a correction found by measurement, not the plan's
/// # assumed "default 0.5 Hz"
///
/// The Phase 2 plan's literal spec says "default 0.5 Hz," reasoning from
/// `coppa-channel`'s Watterson amplitude-fading physics (`doppler_sigma_hz`, the
/// power-PSD sigma that governs `watterson.rs`'s own verified fading-process
/// autocorrelation, `rho(τ)=exp(-2π²σ²τ²)`). Using that literal value (`a` ≈
/// 0.9966 at `hf_standard`'s `T_s`≈26.25 ms) was measured DIRECTLY to fail
/// catastrophically: a controlled diagnostic (`estimator_diagnosis` with
/// temporary per-window debug instrumentation) showed the tracked `h_at(k)`
/// diverging (growing unboundedly across a frame) instead of tracking the real
/// channel, and the full bench gate showed `watterson-moderate` at level 2 NEVER
/// clearing 10% FER anywhere in -6..30 dB (worse than both the pre-Task-1
/// baseline, 18 dB, and Task 1's own regressed 24 dB).
///
/// Root cause (confirmed by a controlled synthetic test: independent,
/// non-overlapping observations of a genuinely static channel converge correctly
/// with `a`≈0.9966 — see `kalman_tracker`'s tests): with `a` this close to 1, the
/// filter barely forgets across a whole frame's ~30-90 steps, so it behaves like
/// one large batch least-squares fit over the ENTIRE frame rather than a LOCAL
/// tracker — exactly the "pooling the whole frame blurs the time-varying channel"
/// failure Task 1's own `EST_WINDOW` comment already warned about, just reached by
/// a different route. The physically-motivated Doppler AMPLITUDE-fading
/// coherence time (~1-10s, i.e. genuinely slow) is real, but it is NOT the
/// dominant driver of the within-frame drift Task 1 measured — that drift is far
/// more consistent with a residual coarse-delay/phase-reference staleness (see
/// Task 1's report), a process an amplitude-fading-derived, mean-reverting AR(1)
/// model doesn't represent well at a near-unity `a`.
///
/// # Correction (2026-07, post-Cascade root-cause investigation): the "~1-10s
/// # coherence time" premise above is wrong for Watterson-Moderate specifically,
/// # and amplitude fading is very likely the dominant driver after all
///
/// The paragraph above's "~1-10s, genuinely slow" coherence-time figure was
/// never checked against `coppa-channel`'s actually-configured Watterson-Moderate
/// Doppler spread (`doppler_spread_hz = 0.5`, i.e. PSD sigma `0.25` — note this
/// module's own "the plan's literal spec says default 0.5 Hz" text a few
/// paragraphs above also conflates the *spread* with the *sigma*, a related unit
/// slip). Plugging the correct sigma into `watterson.rs`'s own verified
/// `rho(τ)=exp(-2π²σ²τ²)` autocorrelation shows a level-2 (`hf_standard`, 1.365 s)
/// frame decorrelates to ~10% correlation by frame-end — the channel loses
/// coherence WITHIN a single frame, not over "1-10s." A follow-on investigation
/// (`crates/coppa-bench/diagnostics/regression_root_cause.rs`) measured a **flat
/// single-tap channel** (no multipath at all, so a "stale coarse-delay
/// reference" isn't even a coherent failure mode there) at Moderate's real
/// Doppler producing FER comparable to or worse than the real 2-tap channel at
/// low-to-mid SNR, and found `LdpcNotConverged` failures are SNR-*independent*
/// across 9-24 dB — the signature of a hard fading-outage floor, not an
/// estimation-quality problem. A companion investigation
/// (`crates/coppa-bench/diagnostics/drift_estimate_quality_diagnosis.rs`) also
/// found the `DriftTracker`-based designs' own tracked delay never converges
/// even at 24 dB on real Watterson-Moderate frames (unlike its clean AWGN-control
/// convergence), because it's chasing a power-weighted average of two
/// independently-fading taps — consistent with the apparent "coarse-delay drift"
/// being a *symptom* of amplitude fading rather than a separate phenomenon this
/// module's AR(1) tap model was ever going to fix. See docs/LIMITATIONS.md's Known
/// Limitations (the "Phase 2 channel estimation" bullet and its follow-on
/// update) for the full account across all four attempts this affects (Task 1,
/// Task 7 here, and the later Replace/Cascade designs).
///
/// A direct, systematic empirical sweep of `a` ∈ {0.5, 0.6, 0.7, 0.8, 0.9, 0.95,
/// 0.99} (a fast reduced-scale FER check, 150 trials/point, watterson-moderate
/// level 2 — run via a scratch harness since deleted per this project's
/// scratch-file-cleanup convention; see `task7_gate.rs` for the full-scale,
/// still-present 400-trials/point gate check) after fixing the
/// overlapping-observation bug (see the module doc's "Why raw per-symbol pilots"
/// section) found ALL of these values perform similarly — none clears the FER≤10%
/// Wilson-bound anywhere in -6..30 dB at this trial count, with `a`∈{0.7,0.8}
/// consistently the (marginal) best, closest at 24 dB (FER≈5.3%, upper 95% CI
/// bound 0.1017 — just barely missing the 0.10 threshold). `a`≈0.80 (`σ_D`≈4.05
/// Hz, rounded to 4.0 Hz here) is the value shipped, as the best-measured point,
/// but this is NOT a claim that retuning `a` alone closes Task 7's acceptance
/// gate: a full 400-trial gate run with this value still only reached FER≤10% at
/// 30 dB on watterson-moderate/level 2 — worse than Task 1's own regressed 24 dB,
/// and far short of the pre-Task-1 baseline's 18 dB. See the Task 7 report for
/// the full honest account of what does and does not work and why further
/// `a`-tuning alone is very unlikely to close the remaining gap.
pub const DEFAULT_SIGMA_D_HZ: f32 = 4.0;

/// AR(1) one-step correlation coefficient for a Gaussian-Doppler-PSD process:
/// `a = exp(-2·(π·σ_D·T_s)²)`.
///
/// This is the standard Gauss-Markov approximation used to track a Gaussian-PSD
/// fading process with a first-order autoregressive model: it matches the AR(1)
/// model's one-step autocorrelation to the TRUE process's autocorrelation at lag
/// `T_s`. It is only a one-lag match — the true Gaussian PSD's autocorrelation
/// decays super-exponentially at large lag while an AR(1) process decays purely
/// exponentially — but this is the well known, standard tracking-filter
/// approximation (matching Jakes/Gauss-Markov channel-tracking literature), and is
/// exactly what `coppa-channel::watterson`'s own verified autocorrelation formula
/// (`rho(τ)=exp(-2π²σ²τ²)`, from `fading_process_autocorrelation_matches_gaussian_psd`)
/// gives at `τ=T_s` when `σ=σ_D`.
pub fn ar1_coefficient(sigma_d_hz: f32, t_s: f32) -> f32 {
    let x = std::f32::consts::PI * sigma_d_hz * t_s;
    (-2.0 * x * x).exp()
}

/// Largest tap count the tracker carries (`KalmanLagSmoother::new` clamps the
/// requested `l` to `1..=MAX_TAPS`). Every per-step state, matrix and scratch
/// vector is a fixed-size array of this many taps (or `MAX_TAPS²` entries), so
/// `advance`, `smoothed` and `equalize_into` make no heap allocations. Matrices
/// use row-major stride `l` (`i * l + j`) inside the first `l * l` entries.
const MAX_TAPS: usize = 8;

/// Entries in a `MAX_TAPS × MAX_TAPS` matrix buffer.
const MAX_TAPS_SQ: usize = MAX_TAPS * MAX_TAPS;

const C_ZERO: Complex32 = Complex32::new(0.0, 0.0);

/// One step's posterior (filtered) state: `L` complex taps + their `L×L` Hermitian
/// covariance (row-major, stride `L`). Only the first `L` taps and first `L*L`
/// covariance entries are meaningful; the rest stay zero.
#[derive(Debug, Clone, Copy)]
struct StepState {
    h: [Complex32; MAX_TAPS],
    p: [Complex32; MAX_TAPS_SQ],
}

impl StepState {
    const ZERO: Self = Self {
        h: [C_ZERO; MAX_TAPS],
        p: [C_ZERO; MAX_TAPS_SQ],
    };
}

/// In-place LU decomposition with partial pivoting of an `l×l` complex matrix
/// (row-major). Overwrites `a` with the multipliers (below diagonal) and `U` (on
/// and above diagonal); returns the row-pivot permutation (`piv[i]` = original row
/// now at position `i`, for `i < l`). Singular pivot directions are left as
/// zero-multiplier rows (matches `solve_ridge`'s existing rank-deficient handling:
/// the Bayesian prior term already keeps every system here well-conditioned in
/// practice, so this is a defensive fallback, not an expected path).
fn lu_decompose(l: usize, a: &mut [Complex32]) -> [usize; MAX_TAPS] {
    let mut piv = [0usize; MAX_TAPS];
    for (i, p) in piv.iter_mut().enumerate() {
        *p = i;
    }
    for col in 0..l {
        let mut best = col;
        for r in (col + 1)..l {
            if a[r * l + col].norm_sqr() > a[best * l + col].norm_sqr() {
                best = r;
            }
        }
        if best != col {
            for c in 0..l {
                a.swap(col * l + c, best * l + c);
            }
            piv.swap(col, best);
        }
        let d = a[col * l + col];
        if d.norm_sqr() < 1e-20 {
            continue;
        }
        for r in (col + 1)..l {
            let f = a[r * l + col] / d;
            a[r * l + col] = f;
            for c in (col + 1)..l {
                let v = a[col * l + c];
                a[r * l + c] -= f * v;
            }
        }
    }
    piv
}

/// Solve `A x = b` from `lu_decompose`'s factors + pivot vector, writing `x` into
/// the first `l` entries of `y`.
fn lu_solve(
    l: usize,
    lu: &[Complex32],
    piv: &[usize],
    b: &[Complex32],
    y: &mut [Complex32; MAX_TAPS],
) {
    for (yi, &p) in y.iter_mut().zip(&piv[..l]) {
        *yi = b[p];
    }
    for col in 0..l {
        let yc = y[col];
        for r in (col + 1)..l {
            let f = lu[r * l + col];
            y[r] -= f * yc;
        }
    }
    for col in (0..l).rev() {
        let d = lu[col * l + col];
        if d.norm_sqr() < 1e-20 {
            y[col] = Complex32::new(0.0, 0.0);
            continue;
        }
        let mut acc = y[col];
        for c in (col + 1)..l {
            acc -= lu[col * l + c] * y[c];
        }
        y[col] = acc / d;
    }
}

/// Full matrix inverse from `lu_decompose`'s factors (solve for each unit vector),
/// written into `inv` (row-major, stride `l`; entries past `l*l` are zeroed).
fn lu_invert(l: usize, lu: &[Complex32], piv: &[usize], inv: &mut [Complex32; MAX_TAPS_SQ]) {
    *inv = [C_ZERO; MAX_TAPS_SQ];
    let mut col = [C_ZERO; MAX_TAPS];
    for j in 0..l {
        let mut e = [C_ZERO; MAX_TAPS];
        e[j] = Complex32::new(1.0, 0.0);
        lu_solve(l, lu, piv, &e, &mut col);
        for (i, &v) in col[..l].iter().enumerate() {
            inv[i * l + j] = v;
        }
    }
}

/// Invert an `l×l` complex matrix (convenience wrapper around decompose+invert),
/// writing the inverse into `out`. `m` is copied into a local work array.
fn invert(l: usize, m: &[Complex32; MAX_TAPS_SQ], out: &mut [Complex32; MAX_TAPS_SQ]) {
    let mut work = *m;
    let piv = lu_decompose(l, &mut work);
    lu_invert(l, &work, &piv, out);
}

/// `predict`: `h_pred = a·h_prev`, `P_pred = a²·P_prev + Q`.
fn predict(l: usize, a: f32, q: &[f32; MAX_TAPS], prev: &StepState) -> StepState {
    let mut out = StepState::ZERO;
    for (o, &hv) in out.h[..l].iter_mut().zip(&prev.h[..l]) {
        *o = hv * a;
    }
    for (o, &pv) in out.p[..l * l].iter_mut().zip(&prev.p[..l * l]) {
        *o = pv * (a * a);
    }
    for (i, &qi) in q[..l].iter().enumerate() {
        out.p[i * l + i] += Complex32::new(qi, 0.0);
    }
    out
}

/// `update`: Bayesian combination of the Gaussian prior `(pred.h, pred.p)` with the
/// weighted pooled-pilot observation `obs = [(carrier_index, z_k, weight_k)]`,
/// `R_kk = sigma_v2/weight_k`.
fn update(
    nc: usize,
    l: usize,
    sigma_v2: f32,
    obs: &[(usize, Complex32, f32)],
    pred: &StepState,
) -> StepState {
    let mut lambda_prior = [C_ZERO; MAX_TAPS_SQ];
    invert(l, &pred.p, &mut lambda_prior);
    let mut a_mat = lambda_prior;
    let mut b_vec = [C_ZERO; MAX_TAPS];
    for (i, b) in b_vec[..l].iter_mut().enumerate() {
        *b = (0..l)
            .map(|j| lambda_prior[i * l + j] * pred.h[j])
            .fold(Complex32::new(0.0, 0.0), |acc, v| acc + v);
    }
    for &(k, z, w) in obs {
        let winv = w / sigma_v2.max(1e-12);
        for i in 0..l {
            let bi = tau(nc, k, i);
            b_vec[i] += bi.conj() * z * winv;
            for j in 0..l {
                a_mat[i * l + j] += bi.conj() * tau(nc, k, j) * winv;
            }
        }
    }
    let piv = lu_decompose(l, &mut a_mat);
    let mut post = StepState::ZERO;
    lu_solve(l, &a_mat, &piv, &b_vec, &mut post.h);
    lu_invert(l, &a_mat, &piv, &mut post.p);
    post
}

/// One RTS backward step: combine `filt_k` (this step's filtered state) with
/// `smooth_next` (the already-smoothed state at `k+1`, using `pred_next` — the
/// one-step-ahead prediction from `filt_k` — as the bridge).
fn rts_step(
    l: usize,
    a: f32,
    filt_k: &StepState,
    pred_next: &StepState,
    smooth_next: &StepState,
) -> StepState {
    let mut inv_pred_p = [C_ZERO; MAX_TAPS_SQ];
    invert(l, &pred_next.p, &mut inv_pred_p);
    // C = a * P_filt_k * inv(P_pred_next)
    let mut c = [C_ZERO; MAX_TAPS_SQ];
    for i in 0..l {
        for j in 0..l {
            let mut acc = Complex32::new(0.0, 0.0);
            for m in 0..l {
                acc += filt_k.p[i * l + m] * inv_pred_p[m * l + j];
            }
            c[i * l + j] = acc * a;
        }
    }
    let mut diff_h = [C_ZERO; MAX_TAPS];
    for ((d, &s), &p) in diff_h[..l]
        .iter_mut()
        .zip(&smooth_next.h[..l])
        .zip(&pred_next.h[..l])
    {
        *d = s - p;
    }
    let mut h_smooth = filt_k.h;
    for (i, hs) in h_smooth[..l].iter_mut().enumerate() {
        let mut acc = Complex32::new(0.0, 0.0);
        for j in 0..l {
            acc += c[i * l + j] * diff_h[j];
        }
        *hs += acc;
    }
    let mut diff_p = [C_ZERO; MAX_TAPS_SQ];
    for ((d, &s), &p) in diff_p[..l * l]
        .iter_mut()
        .zip(&smooth_next.p[..l * l])
        .zip(&pred_next.p[..l * l])
    {
        *d = s - p;
    }
    let mut tmp = [C_ZERO; MAX_TAPS_SQ];
    for i in 0..l {
        for j in 0..l {
            let mut acc = Complex32::new(0.0, 0.0);
            for m in 0..l {
                acc += c[i * l + m] * diff_p[m * l + j];
            }
            tmp[i * l + j] = acc;
        }
    }
    let mut p_smooth = filt_k.p;
    for i in 0..l {
        for j in 0..l {
            let mut acc = Complex32::new(0.0, 0.0);
            for m in 0..l {
                acc += tmp[i * l + m] * c[j * l + m].conj();
            }
            p_smooth[i * l + j] += acc;
        }
    }
    StepState {
        h: h_smooth,
        p: p_smooth,
    }
}

/// A finalized (lag-2 smoothed) tap estimate for one estimation window, with a
/// full per-carrier noise variance derived from the tracked covariance (not a
/// single frame-wide scalar) — the Kalman covariance directly answers "how
/// uncertain is `H(k)` given everything the tracker has seen," which is a strictly
/// more informative quantity than [`super::delay_domain::DelayDomainEstimator`]'s
/// single residual-variance scalar.
#[derive(Debug)]
pub struct TrackedTaps {
    nc: usize,
    l: usize,
    taps: [Complex32; MAX_TAPS],
    cov: [Complex32; MAX_TAPS_SQ],
    sigma_v2: f32,
}

impl TrackedTaps {
    /// Evaluate the fitted delay-domain model at a given active-carrier index.
    pub fn h_at(&self, carrier: usize) -> Complex32 {
        self.taps[..self.l]
            .iter()
            .enumerate()
            .map(|(ell, &h)| h * tau(self.nc, carrier, ell))
            .fold(Complex32::new(0.0, 0.0), |acc, v| acc + v)
    }

    /// `Var(H(k))` from the tracked covariance: the quadratic form `bᴴ·P·b` where
    /// `b[ℓ] = τ(k,ℓ)`. Real by construction (P is Hermitian); floored to avoid a
    /// literal zero downstream.
    ///
    /// # The tracker's posterior uncertainty about the CHANNEL TAP, not a
    /// # receiver observation-noise estimate
    ///
    /// Unlike [`super::delay_domain::DelayDomainEstimator`]'s `noise_var` (a
    /// per-observation residual variance from the least-squares fit — an actual
    /// estimate of `σ_v²`, the noise on the received sample), this is purely
    /// a function of the Kalman covariance `P`: how confident the tracker is about
    /// `h`, given everything it has observed so far. As the tracker accumulates
    /// evidence within a frame, `P` (and hence this value) shrinks regardless of
    /// the actual receiver noise floor.
    ///
    /// Previously fed directly into [`Self::equalize`]'s LLR-facing noise output —
    /// flagged as a suspected overconfidence source since Task 7,
    /// fixed by the Cascaded design:
    /// `equalize` now uses the tracker's fixed `sigma_v2` observation-noise floor
    /// instead. This accessor is kept, unchanged, as an honest diagnostic for the
    /// tracker's own posterior tap uncertainty — just no longer what feeds the
    /// decoder.
    pub fn noise_at(&self, carrier: usize) -> f32 {
        let l = self.l;
        let mut b = [C_ZERO; MAX_TAPS];
        for (ell, bv) in b[..l].iter_mut().enumerate() {
            *bv = tau(self.nc, carrier, ell);
        }
        let mut acc = Complex32::new(0.0, 0.0);
        for i in 0..l {
            for j in 0..l {
                acc += b[i].conj() * self.cov[i * l + j] * b[j];
            }
        }
        acc.re.max(1e-10)
    }

    /// Zero-force equalize `carriers`, returning per-carrier `(x̂, effective noise)`
    /// — same call signature and shape as
    /// [`super::delay_domain::DelayDomainEstimator::equalize`]. The noise fed
    /// downstream is `sigma_v2/|Ĥ(k)|²` — the tracker's fixed per-frame
    /// observation-noise floor (the same `sigma_v2` used as the Kalman
    /// update's `R`, see [`KalmanLagSmoother::new`]'s doc), matching the
    /// exact shape `DelayDomainEstimator::equalize` already uses.
    ///
    /// # Fixed: previously fed the tracker's posterior tap variance instead
    ///
    /// Earlier versions of this method used `noise_at(k)/|Ĥ(k)|²` (the
    /// Kalman covariance's posterior tap-variance estimate) here instead —
    /// a suspected LLR-overconfidence bug, flagged but not fixed since Task
    /// 7: as the
    /// tracker accumulates evidence within a frame, its posterior
    /// confidence about the channel TAP shrinks regardless of the actual
    /// receiver noise floor, which is a different quantity from the
    /// observation noise the LLR calculation actually wants. Fixed as part
    /// of the Cascaded design, which reintroduces this tracker as a live payload path.
    /// [`Self::noise_at`] itself is unchanged and still available as an
    /// honest accessor for the tracker's own posterior tap uncertainty — it
    /// simply no longer feeds the decoder.
    pub fn equalize(&self, carriers: &[Complex32]) -> (Vec<Complex32>, Vec<f32>) {
        let mut xhat = Vec::with_capacity(carriers.len());
        let mut noise = Vec::with_capacity(carriers.len());
        self.equalize_into(carriers, &mut xhat, &mut noise);
        (xhat, noise)
    }

    /// [`Self::equalize`] into caller-owned buffers: clears `xhat` and `noise`,
    /// then pushes one `(x̂, effective noise)` pair per carrier, computed exactly
    /// as `equalize` computes them. Allocates nothing once both buffers have
    /// capacity for `carriers.len()` entries.
    pub(crate) fn equalize_into(
        &self,
        carriers: &[Complex32],
        xhat: &mut Vec<Complex32>,
        noise: &mut Vec<f32>,
    ) {
        xhat.clear();
        noise.clear();
        for (k, &y) in carriers.iter().enumerate() {
            let h = self.h_at(k);
            let h_sq = h.norm_sqr();
            if h_sq >= 1e-4 {
                xhat.push(y / h);
                noise.push(self.sigma_v2 / h_sq);
            } else {
                xhat.push(Complex32::new(0.0, 0.0));
                noise.push(1e6 * self.sigma_v2);
            }
        }
    }
}

/// Stateful AR(1) Kalman filter + lag-2 fixed-lag (RTS) smoother over a sequence of
/// per-symbol pooled-pilot observations within one frame. See the module doc for
/// the full model.
#[derive(Debug)]
pub struct KalmanLagSmoother {
    nc: usize,
    l: usize,
    a: f32,
    sigma_v2: f32,
    q: [f32; MAX_TAPS],
    init: StepState,
    filt: Vec<StepState>,
}

impl KalmanLagSmoother {
    /// Initialize from the frame's probe-derived tap estimate `h_probe` (already in
    /// the same coarse-delay-derotated reference frame the caller will feed to
    /// [`Self::advance`]).
    ///
    /// `sigma_v2` is the per-weight-1 observation noise floor, derived ONCE per
    /// frame (typically from the probe fit's own residual — see
    /// `CoppaModem::probe_calibration`'s call site), not re-estimated per window.
    /// This mirrors the fixed-vs-adaptive lesson from `estimate_coarse_delay`'s
    /// `calibrated_bias` (Task 1's Bug 1): Task 1's REJECTED per-window re-fit
    /// attempt corrupted the LDPC-facing noise variance specifically because it let
    /// individual thin/noisy windows re-derive their own noise scale, producing
    /// `noise_var` maxima in the billions on bad windows. Using one frame-global
    /// noise floor for `R` avoids that failure mode entirely; the actual per-window,
    /// per-carrier noise the decoder ultimately sees still varies correctly via the
    /// tracked covariance (`TrackedTaps::noise_at`), which is informed by how many
    /// (and how reliable) observations each window actually contributed — it just
    /// isn't allowed to swing the assumed noise floor itself window-to-window.
    pub fn new(nc: usize, l: usize, a: f32, sigma_v2: f32, h_probe: &[Complex32]) -> Self {
        Self::with_capacity(nc, l, a, sigma_v2, h_probe, 0)
    }

    /// [`Self::new`], with room reserved for `steps` calls to [`Self::advance`]:
    /// up to that many steps, `advance` and [`Self::smoothed`] make no heap
    /// allocations (the per-step state is fixed-size; only the step history grows).
    pub(crate) fn with_capacity(
        nc: usize,
        l: usize,
        a: f32,
        sigma_v2: f32,
        h_probe: &[Complex32],
        steps: usize,
    ) -> Self {
        let l = l.clamp(1, MAX_TAPS);
        let mut h0 = [C_ZERO; MAX_TAPS];
        let n_copy = l.min(h_probe.len());
        h0[..n_copy].copy_from_slice(&h_probe[..n_copy]);
        let a2 = a * a;
        let mut p0 = [C_ZERO; MAX_TAPS_SQ];
        let mut q = [0.0f32; MAX_TAPS];
        for i in 0..l {
            let power = h0[i].norm_sqr().max(1e-6);
            p0[i * l + i] = Complex32::new(power, 0.0);
            q[i] = ((1.0 - a2) * power).max(1e-8);
        }
        Self {
            nc,
            l,
            a,
            sigma_v2: sigma_v2.max(1e-9),
            q,
            init: StepState { h: h0, p: p0 },
            filt: Vec::with_capacity(steps),
        }
    }

    /// Feed one step's pooled observation (already coarse-delay-derotated by the
    /// caller), running predict+update and appending the new filtered state.
    /// Must be called once per estimation window, in time order, before any
    /// [`Self::smoothed`] call for that or an earlier window.
    pub fn advance(&mut self, obs: &[(usize, Complex32, f32)]) {
        let prev = self.filt.last().unwrap_or(&self.init);
        let pred = predict(self.l, self.a, &self.q, prev);
        let post = update(self.nc, self.l, self.sigma_v2, obs, &pred);
        self.filt.push(post);
    }

    /// Lag-2 fixed-lag smoothed tap estimate for step `t` (0-indexed, in the order
    /// `advance` was called), using up to 2 steps of hindsight (`t+1`, `t+2`) if
    /// they've been `advance`d — fewer near the end of the sequence (graceful
    /// degrade to the causal filter output for the very last step).
    pub fn smoothed(&self, t: usize) -> TrackedTaps {
        let n = self.filt.len();
        assert!(t < n, "smoothed({t}) called before that step was advanced");
        let lag = (n - 1 - t).min(2);
        let mut smooth = self.filt[t + lag];
        for k in (t..t + lag).rev() {
            let pred_next = predict(self.l, self.a, &self.q, &self.filt[k]);
            smooth = rts_step(self.l, self.a, &self.filt[k], &pred_next, &smooth);
        }
        TrackedTaps {
            nc: self.nc,
            l: self.l,
            taps: smooth.h,
            cov: smooth.p,
            sigma_v2: self.sigma_v2,
        }
    }

    /// Test-only: the raw CAUSAL filter output at step `t` (lag-0, no RTS
    /// hindsight) — used to directly verify [`Self::smoothed`] actually reduces
    /// variance/error relative to the causal filter, not just adds latency.
    #[cfg(test)]
    fn causal_only(&self, t: usize) -> TrackedTaps {
        let f = &self.filt[t];
        TrackedTaps {
            nc: self.nc,
            l: self.l,
            taps: f.h,
            cov: f.p,
            sigma_v2: self.sigma_v2,
        }
    }
}

/// Test-only reference: the `Vec`-based tracker exactly as it stood before the
/// fixed-size-array rewrite (COP-290 Phase 5), copied verbatim (doc comments
/// dropped). `array_tracker_matches_vec_reference_bit_for_bit` checks the array
/// implementation against it bit for bit. The one change: `tau_basis` here names
/// the out-of-line [`super::tau`] the array tracker calls, so both evaluate the
/// basis through the same compiled scalar call (see `tau`'s doc for the macOS
/// result this prevents).
#[cfg(test)]
mod vec_reference {
    use super::tau as tau_basis;
    use num_complex::Complex32;

    #[derive(Debug, Clone)]
    struct StepState {
        h: Vec<Complex32>,
        p: Vec<Complex32>,
    }

    fn lu_decompose(l: usize, a: &mut [Complex32]) -> Vec<usize> {
        let mut piv: Vec<usize> = (0..l).collect();
        for col in 0..l {
            let mut best = col;
            for r in (col + 1)..l {
                if a[r * l + col].norm_sqr() > a[best * l + col].norm_sqr() {
                    best = r;
                }
            }
            if best != col {
                for c in 0..l {
                    a.swap(col * l + c, best * l + c);
                }
                piv.swap(col, best);
            }
            let d = a[col * l + col];
            if d.norm_sqr() < 1e-20 {
                continue;
            }
            for r in (col + 1)..l {
                let f = a[r * l + col] / d;
                a[r * l + col] = f;
                for c in (col + 1)..l {
                    let v = a[col * l + c];
                    a[r * l + c] -= f * v;
                }
            }
        }
        piv
    }

    fn lu_solve(l: usize, lu: &[Complex32], piv: &[usize], b: &[Complex32]) -> Vec<Complex32> {
        let mut y: Vec<Complex32> = piv.iter().map(|&p| b[p]).collect();
        for col in 0..l {
            let yc = y[col];
            for r in (col + 1)..l {
                let f = lu[r * l + col];
                y[r] -= f * yc;
            }
        }
        for col in (0..l).rev() {
            let d = lu[col * l + col];
            if d.norm_sqr() < 1e-20 {
                y[col] = Complex32::new(0.0, 0.0);
                continue;
            }
            let mut acc = y[col];
            for c in (col + 1)..l {
                acc -= lu[col * l + c] * y[c];
            }
            y[col] = acc / d;
        }
        y
    }

    fn lu_invert(l: usize, lu: &[Complex32], piv: &[usize]) -> Vec<Complex32> {
        let mut inv = vec![Complex32::new(0.0, 0.0); l * l];
        for j in 0..l {
            let mut e = vec![Complex32::new(0.0, 0.0); l];
            e[j] = Complex32::new(1.0, 0.0);
            let col = lu_solve(l, lu, piv, &e);
            for i in 0..l {
                inv[i * l + j] = col[i];
            }
        }
        inv
    }

    fn invert(l: usize, m: &[Complex32]) -> Vec<Complex32> {
        let mut work = m.to_vec();
        let piv = lu_decompose(l, &mut work);
        lu_invert(l, &work, &piv)
    }

    fn predict(a: f32, q: &[f32], prev: &StepState) -> StepState {
        let l = prev.h.len();
        let h = prev.h.iter().map(|&hv| hv * a).collect();
        let mut p: Vec<Complex32> = prev.p.iter().map(|&pv| pv * (a * a)).collect();
        for i in 0..l {
            p[i * l + i] += Complex32::new(q[i], 0.0);
        }
        StepState { h, p }
    }

    fn update(
        nc: usize,
        l: usize,
        sigma_v2: f32,
        obs: &[(usize, Complex32, f32)],
        pred: &StepState,
    ) -> StepState {
        let lambda_prior = invert(l, &pred.p);
        let mut a_mat = lambda_prior.clone();
        let mut b_vec: Vec<Complex32> = (0..l)
            .map(|i| {
                (0..l)
                    .map(|j| lambda_prior[i * l + j] * pred.h[j])
                    .fold(Complex32::new(0.0, 0.0), |acc, v| acc + v)
            })
            .collect();
        for &(k, z, w) in obs {
            let winv = w / sigma_v2.max(1e-12);
            for i in 0..l {
                let bi = tau_basis(nc, k, i);
                b_vec[i] += bi.conj() * z * winv;
                for j in 0..l {
                    a_mat[i * l + j] += bi.conj() * tau_basis(nc, k, j) * winv;
                }
            }
        }
        let piv = lu_decompose(l, &mut a_mat);
        let h_post = lu_solve(l, &a_mat, &piv, &b_vec);
        let p_post = lu_invert(l, &a_mat, &piv);
        StepState {
            h: h_post,
            p: p_post,
        }
    }

    fn rts_step(
        a: f32,
        filt_k: &StepState,
        pred_next: &StepState,
        smooth_next: &StepState,
    ) -> StepState {
        let l = filt_k.h.len();
        let inv_pred_p = invert(l, &pred_next.p);
        // C = a * P_filt_k * inv(P_pred_next)
        let mut c = vec![Complex32::new(0.0, 0.0); l * l];
        for i in 0..l {
            for j in 0..l {
                let mut acc = Complex32::new(0.0, 0.0);
                for m in 0..l {
                    acc += filt_k.p[i * l + m] * inv_pred_p[m * l + j];
                }
                c[i * l + j] = acc * a;
            }
        }
        let diff_h: Vec<Complex32> = (0..l).map(|i| smooth_next.h[i] - pred_next.h[i]).collect();
        let mut h_smooth = filt_k.h.clone();
        for i in 0..l {
            let mut acc = Complex32::new(0.0, 0.0);
            for j in 0..l {
                acc += c[i * l + j] * diff_h[j];
            }
            h_smooth[i] += acc;
        }
        let diff_p: Vec<Complex32> = (0..l * l)
            .map(|i| smooth_next.p[i] - pred_next.p[i])
            .collect();
        let mut tmp = vec![Complex32::new(0.0, 0.0); l * l];
        for i in 0..l {
            for j in 0..l {
                let mut acc = Complex32::new(0.0, 0.0);
                for m in 0..l {
                    acc += c[i * l + m] * diff_p[m * l + j];
                }
                tmp[i * l + j] = acc;
            }
        }
        let mut p_smooth = filt_k.p.clone();
        for i in 0..l {
            for j in 0..l {
                let mut acc = Complex32::new(0.0, 0.0);
                for m in 0..l {
                    acc += tmp[i * l + m] * c[j * l + m].conj();
                }
                p_smooth[i * l + j] += acc;
            }
        }
        StepState {
            h: h_smooth,
            p: p_smooth,
        }
    }

    #[derive(Debug)]
    pub struct TrackedTaps {
        pub(super) nc: usize,
        pub(super) taps: Vec<Complex32>,
        pub(super) cov: Vec<Complex32>,
        pub(super) sigma_v2: f32,
    }

    impl TrackedTaps {
        pub fn h_at(&self, carrier: usize) -> Complex32 {
            self.taps
                .iter()
                .enumerate()
                .map(|(ell, &h)| h * tau_basis(self.nc, carrier, ell))
                .fold(Complex32::new(0.0, 0.0), |acc, v| acc + v)
        }

        pub fn noise_at(&self, carrier: usize) -> f32 {
            let l = self.taps.len();
            let b: Vec<Complex32> = (0..l).map(|ell| tau_basis(self.nc, carrier, ell)).collect();
            let mut acc = Complex32::new(0.0, 0.0);
            for i in 0..l {
                for j in 0..l {
                    acc += b[i].conj() * self.cov[i * l + j] * b[j];
                }
            }
            acc.re.max(1e-10)
        }

        pub fn equalize(&self, carriers: &[Complex32]) -> (Vec<Complex32>, Vec<f32>) {
            let mut xhat = Vec::with_capacity(carriers.len());
            let mut noise = Vec::with_capacity(carriers.len());
            for (k, &y) in carriers.iter().enumerate() {
                let h = self.h_at(k);
                let h_sq = h.norm_sqr();
                if h_sq >= 1e-4 {
                    xhat.push(y / h);
                    noise.push(self.sigma_v2 / h_sq);
                } else {
                    xhat.push(Complex32::new(0.0, 0.0));
                    noise.push(1e6 * self.sigma_v2);
                }
            }
            (xhat, noise)
        }
    }

    #[derive(Debug)]
    pub struct KalmanLagSmoother {
        nc: usize,
        l: usize,
        a: f32,
        sigma_v2: f32,
        q: Vec<f32>,
        init: StepState,
        filt: Vec<StepState>,
    }

    impl KalmanLagSmoother {
        pub fn new(nc: usize, l: usize, a: f32, sigma_v2: f32, h_probe: &[Complex32]) -> Self {
            let l = l.clamp(1, 8);
            let mut h0 = vec![Complex32::new(0.0, 0.0); l];
            let n_copy = l.min(h_probe.len());
            h0[..n_copy].copy_from_slice(&h_probe[..n_copy]);
            let a2 = a * a;
            let mut p0 = vec![Complex32::new(0.0, 0.0); l * l];
            let mut q = vec![0.0f32; l];
            for i in 0..l {
                let power = h0[i].norm_sqr().max(1e-6);
                p0[i * l + i] = Complex32::new(power, 0.0);
                q[i] = ((1.0 - a2) * power).max(1e-8);
            }
            Self {
                nc,
                l,
                a,
                sigma_v2: sigma_v2.max(1e-9),
                q,
                init: StepState { h: h0, p: p0 },
                filt: Vec::new(),
            }
        }

        pub fn advance(&mut self, obs: &[(usize, Complex32, f32)]) {
            let prev = self.filt.last().unwrap_or(&self.init);
            let pred = predict(self.a, &self.q, prev);
            let post = update(self.nc, self.l, self.sigma_v2, obs, &pred);
            self.filt.push(post);
        }

        pub fn smoothed(&self, t: usize) -> TrackedTaps {
            let n = self.filt.len();
            assert!(t < n, "smoothed({t}) called before that step was advanced");
            let lag = (n - 1 - t).min(2);
            let mut smooth = self.filt[t + lag].clone();
            for k in (t..t + lag).rev() {
                let pred_next = predict(self.a, &self.q, &self.filt[k]);
                smooth = rts_step(self.a, &self.filt[k], &pred_next, &smooth);
            }
            TrackedTaps {
                nc: self.nc,
                taps: smooth.h,
                cov: smooth.p,
                sigma_v2: self.sigma_v2,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::{RngExt, SeedableRng};

    #[test]
    fn recursion_converges_correctly_for_independent_observations_of_a_static_channel() {
        // Regression test from the Task 7 investigation: a Kalman filter fed
        // GENUINELY INDEPENDENT (non-overlapping) observations of a truly static
        // channel, with `a` close to 1, should converge to an accurate, INCREASINGLY
        // CONFIDENT (shrinking noise_at) estimate — this is what isolated the real
        // bug (feeding overlapping/correlated POOLED windows, since fixed in
        // `coppa_modem.rs`, not this core recursion) from a hypothesis that the
        // recursion itself was broken. Kept as a permanent regression guard: if this
        // ever stops converging accurately/confidently, the core predict/update math
        // has regressed.
        let nc = 48;
        let l = 2;
        let h0 = Complex32::from_polar(2.0, 0.3);
        let h1 = Complex32::from_polar(0.5, -0.8);
        let true_h = move |k: usize| h0 * tau_basis(nc, k, 0) + h1 * tau_basis(nc, k, 1);
        let pilot_idx: [usize; 8] = [0, 6, 12, 18, 24, 30, 36, 42];
        let sigma_v2 = 50.0f32;
        let weight = 2.0f32;
        let a = 0.9966f32;

        let h_probe = vec![h0, h1];
        let mut tracker = KalmanLagSmoother::new(nc, l, a, sigma_v2, &h_probe);
        let mut rng = StdRng::seed_from_u64(99);
        let n_steps = 44;
        for _ in 0..n_steps {
            let obs: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| {
                    (
                        k,
                        true_h(k) + complex_gaussian(&mut rng, sigma_v2 / weight),
                        weight,
                    )
                })
                .collect();
            tracker.advance(&obs);
        }
        let tt = tracker.smoothed(n_steps - 1);
        let err = (tt.h_at(24) - true_h(24)).norm();
        let nv = tt.noise_at(24);
        assert!(
            err < 0.3,
            "expected the tracker to converge near the true static value, got h_at(24)={:?} true={:?} (err={err})",
            tt.h_at(24),
            true_h(24)
        );
        assert!(
            (0.01..5.0).contains(&nv),
            "expected a modestly small, non-exploding, non-collapsed noise_at after \
             44 genuinely independent observations, got {nv}"
        );
    }

    #[test]
    fn lag2_smoothing_reduces_error_and_noise_versus_the_causal_filter_alone() {
        // Direct verification that `smoothed()` is actually doing something beyond
        // adding latency: on noisy per-step observations of a genuinely (slowly)
        // drifting channel, the lag-2 RTS-smoothed estimate at an interior step
        // should have LOWER error against ground truth AND lower noise_at() than
        // the raw causal filter output at that same step (which only saw data up
        // to and including that step, not the 2 subsequent steps' hindsight).
        let nc = 48;
        let l = 2;
        let a = 0.85f32;
        let h1_fixed = Complex32::from_polar(0.5, -0.8);
        let pilot_idx: [usize; 4] = [0, 12, 24, 36]; // sparse, so single-step noise matters
        let sigma_v2 = 0.3f32;
        let n_steps = 20;

        // h0 drifts linearly in phase (a smooth, slow drift a lag-2 window should
        // usefully average over without blurring it away).
        let h0_at = |t: usize| Complex32::from_polar(1.5, 0.1 * t as f32);
        let true_h_at = |t: usize| {
            let h0 = h0_at(t);
            move |k: usize| h0 * tau_basis(nc, k, 0) + h1_fixed * tau_basis(nc, k, 1)
        };

        let mut rng = StdRng::seed_from_u64(42);
        let h_probe = vec![h0_at(0), h1_fixed];
        let mut tracker = KalmanLagSmoother::new(nc, l, a, sigma_v2, &h_probe);
        for t in 0..n_steps {
            let th = true_h_at(t);
            let obs: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| (k, th(k) + complex_gaussian(&mut rng, sigma_v2), 1.0))
                .collect();
            tracker.advance(&obs);
        }

        // Compare at several interior steps (away from the very end, where lag
        // necessarily shrinks to 0 and smoothed==causal by construction).
        let mut causal_err_sum = 0.0f32;
        let mut smooth_err_sum = 0.0f32;
        let mut causal_noise_sum = 0.0f32;
        let mut smooth_noise_sum = 0.0f32;
        for t in 2..(n_steps - 3) {
            let th = true_h_at(t);
            let causal = tracker.causal_only(t);
            let smooth = tracker.smoothed(t);
            causal_err_sum += (causal.h_at(24) - th(24)).norm_sqr();
            smooth_err_sum += (smooth.h_at(24) - th(24)).norm_sqr();
            causal_noise_sum += causal.noise_at(24);
            smooth_noise_sum += smooth.noise_at(24);
        }
        assert!(
            smooth_err_sum < causal_err_sum,
            "lag-2 smoothing should reduce error vs the causal filter alone: \
             smooth_err_sum={smooth_err_sum} causal_err_sum={causal_err_sum}"
        );
        assert!(
            smooth_noise_sum < causal_noise_sum,
            "lag-2 smoothing should reduce noise_at() vs the causal filter alone: \
             smooth_noise_sum={smooth_noise_sum} causal_noise_sum={causal_noise_sum}"
        );
    }

    fn complex_gaussian(rng: &mut StdRng, variance: f32) -> Complex32 {
        let std = (variance / 2.0).sqrt();
        let u1: f32 = rng.random::<f32>().max(1e-10);
        let u2: f32 = rng.random();
        let r = std * (-2.0 * u1.ln()).sqrt();
        let theta = std::f32::consts::TAU * u2;
        Complex32::new(r * theta.cos(), r * theta.sin())
    }

    #[test]
    fn ar1_coefficient_matches_watterson_autocorrelation_form() {
        // coppa-channel's own verified formula: rho(tau) = exp(-2 pi^2 sigma^2 tau^2).
        // At sigma=0.5 Hz, tau=0.2s the crate's test measures rho ~ 0.821 (see
        // watterson.rs::fading_process_autocorrelation_matches_gaussian_psd). Our
        // `a` at the same (sigma, tau) should reproduce that continuous-limit value
        // closely (the crate's own test notes the discrete grid perturbs its
        // measured rho somewhat off the continuous prediction; we're checking the
        // continuous formula here, so use a tight tolerance).
        let a = ar1_coefficient(0.5, 0.2);
        assert!(
            (a - 0.821).abs() < 0.01,
            "expected ~0.821 (continuous Gaussian-PSD autocorrelation), got {a}"
        );
    }

    #[test]
    fn ar1_coefficient_uses_the_empirically_calibrated_default() {
        // hf_standard: T_s = 1260/48000 ~ 26.25ms. `DEFAULT_SIGMA_D_HZ` (see its
        // doc) is an empirically-calibrated 4.0 Hz, NOT Watterson-Moderate's
        // literal 0.5 Hz physical Doppler spread (that literal value gives
        // a~0.9966, which was measured to diverge/over-integrate across a whole
        // frame — see the constant's doc for the full account). At 4.0 Hz, `a`
        // should land close to the ~0.80 the empirical sweep found best.
        let t_s = 1260.0 / 48_000.0;
        let a = ar1_coefficient(DEFAULT_SIGMA_D_HZ, t_s);
        assert!(
            (a - 0.80).abs() < 0.02,
            "expected a close to the empirically-tuned ~0.80, got {a}"
        );
    }

    /// Two-tap synthetic channel, matching `delay_domain.rs`'s test fixture.
    fn two_tap_h(nc: usize, h0: Complex32, h5: Complex32) -> impl Fn(usize) -> Complex32 {
        move |k: usize| h0 * tau_basis(nc, k, 0) + h5 * tau_basis(nc, k, 5)
    }

    #[test]
    fn tracks_a_slowly_drifting_two_tap_channel() {
        // The true channel's h0 tap amplitude ramps down linearly over 40 steps
        // (a stand-in for genuine Doppler-driven drift within a frame) while h5
        // stays fixed. A tracker with a reasonable `a` should follow the ramp
        // far better than freezing at the initial (step-0) estimate would.
        let nc = 48;
        let l = 6;
        let steps = 40;
        let pilot_idx: [usize; 8] = [0, 6, 12, 18, 24, 30, 36, 42];
        let mut rng = StdRng::seed_from_u64(11);
        let noise_var = 0.02;

        let h5 = Complex32::from_polar(0.6, -0.4);
        let a = 0.995; // similar order to the real hf_standard AR(1) value
        let h_probe: Vec<Complex32> = {
            let h0 = Complex32::from_polar(0.6, 0.2);
            let true_h = two_tap_h(nc, h0, h5);
            let obs: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| (k, true_h(k) + complex_gaussian(&mut rng, noise_var), 1.0))
                .collect();
            super::super::delay_domain::DelayDomainEstimator::fit(nc, l, &obs)
                .taps()
                .to_vec()
        };
        let mut tracker = KalmanLagSmoother::new(nc, l, a, noise_var, &h_probe);

        let mut frozen_err_sum = 0.0f32;
        let mut tracked_err_sum = 0.0f32;
        let frozen = super::super::delay_domain::DelayDomainEstimator::fit(
            nc,
            l,
            &pilot_idx
                .iter()
                .map(|&k| {
                    let h0 = Complex32::from_polar(0.6, 0.2);
                    (
                        k,
                        two_tap_h(nc, h0, h5)(k) + complex_gaussian(&mut rng, noise_var),
                        1.0,
                    )
                })
                .collect::<Vec<_>>(),
        );

        for t in 0..steps {
            let frac = t as f32 / (steps - 1) as f32;
            let h0_amp = 0.6 * (1.0 - 0.9 * frac); // ramps from 0.6 down to 0.06
            let h0 = Complex32::from_polar(h0_amp, 0.2);
            let true_h = two_tap_h(nc, h0, h5);
            let obs: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| (k, true_h(k) + complex_gaussian(&mut rng, noise_var), 1.0))
                .collect();
            tracker.advance(&obs);

            let mse_at = |est_h_at: &dyn Fn(usize) -> Complex32| -> f32 {
                (0..nc)
                    .map(|k| (est_h_at(k) - true_h(k)).norm_sqr())
                    .sum::<f32>()
                    / nc as f32
            };
            frozen_err_sum += mse_at(&|k| frozen.h_at(k));
        }
        for t in 0..steps {
            let tt = tracker.smoothed(t);
            let frac = t as f32 / (steps - 1) as f32;
            let h0_amp = 0.6 * (1.0 - 0.9 * frac);
            let h0 = Complex32::from_polar(h0_amp, 0.2);
            let true_h = two_tap_h(nc, h0, h5);
            tracked_err_sum += (0..nc)
                .map(|k| (tt.h_at(k) - true_h(k)).norm_sqr())
                .sum::<f32>()
                / nc as f32;
        }

        assert!(
            tracked_err_sum < 0.3 * frozen_err_sum,
            "tracker should track the drift far better than a frozen initial fit: \
             tracked_sum={tracked_err_sum}, frozen_sum={frozen_err_sum}"
        );
    }

    #[test]
    fn a_momentary_deep_fade_does_not_corrupt_the_track() {
        // Regression test matching the REAL per-window SNR-collapse scenario Task 1
        // hit in Watterson fading (a momentary deep fade — |h| collapsing toward
        // zero — makes one window's observations far less informative), as opposed
        // to a raw additive-noise-floor mismatch. This design deliberately uses a
        // FIXED, frame-global `sigma_v2` (the additive/thermal noise floor, derived
        // once from the probe) rather than re-deriving it per window — exactly
        // because Task 1's rejected per-window re-fit corrupted the LDPC-facing
        // noise variance by re-estimating noise scale from thin, sometimes-faded
        // windows. A genuine amplitude fade does NOT change the true additive noise
        // floor, so this tracker's fixed-`sigma_v2` assumption stays valid straight
        // through the fade, and the AR(1) prior should carry the state through the
        // low-information window without corruption.
        let nc = 48;
        let l = 6;
        let h5 = Complex32::from_polar(0.7, -1.0);
        let pilot_idx: [usize; 8] = [0, 6, 12, 18, 24, 30, 36, 42];
        let noise_var = 0.02; // stationary additive noise floor throughout
        let a = 0.995;
        let fade_step: usize = 6;
        let n_steps = 12;

        // h0's amplitude dips to near-zero at `fade_step` and recovers — a stand-in
        // for one window landing in a deep Rayleigh fade, then fading back up.
        let h0_at = |t: usize| -> Complex32 {
            let dist = (t as i32 - fade_step as i32).unsigned_abs() as f32;
            let amp = 0.7 * (1.0 - (-0.5 * dist * dist).exp() * 0.98); // ~0.014 at t=fade_step
            Complex32::from_polar(amp, 0.3)
        };
        let true_h_at = |t: usize| two_tap_h(nc, h0_at(t), h5);

        let mut rng = StdRng::seed_from_u64(3);
        let h_probe = super::super::delay_domain::DelayDomainEstimator::fit(
            nc,
            l,
            &pilot_idx
                .iter()
                .map(|&k| {
                    (
                        k,
                        true_h_at(0)(k) + complex_gaussian(&mut rng, noise_var),
                        1.0,
                    )
                })
                .collect::<Vec<_>>(),
        )
        .taps()
        .to_vec();
        let mut tracker = KalmanLagSmoother::new(nc, l, a, noise_var, &h_probe);

        for t in 0..n_steps {
            let true_h = true_h_at(t);
            let obs: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| (k, true_h(k) + complex_gaussian(&mut rng, noise_var), 1.0))
                .collect();
            tracker.advance(&obs);
        }

        // Steps away from the fade should track the true (recovered) channel
        // accurately, and no noise_at() anywhere should have exploded — the AR(1)
        // prior should carry the state through the low-SNR window gracefully.
        let mut max_noise = 0.0f32;
        for t in 0..n_steps {
            let tt = tracker.smoothed(t);
            for k in 0..nc {
                max_noise = max_noise.max(tt.noise_at(k));
            }
            if !(fade_step.saturating_sub(2)..=fade_step + 2).contains(&t) {
                let true_h = true_h_at(t);
                let mse: f32 = (0..nc)
                    .map(|k| (tt.h_at(k) - true_h(k)).norm_sqr())
                    .sum::<f32>()
                    / nc as f32;
                assert!(
                    mse < 0.2,
                    "step {t} (away from the fade) should still track well, got mse={mse}"
                );
            }
        }
        assert!(
            max_noise < 50.0,
            "no per-carrier noise estimate should explode from one faded window, got max {max_noise}"
        );
    }

    #[test]
    fn equalize_uses_fixed_observation_noise_not_posterior_tap_variance() {
        let nc = 48;
        let l = 2;
        let h0 = Complex32::from_polar(1.0, 0.0);
        let h1 = Complex32::from_polar(0.5, 0.5);
        // Taps at ell=0,1 directly (not the shared two_tap_h test helper,
        // which places its second tap at ell=5 -- inconsistent with l=2
        // here, since ell=5 isn't representable in a 2-dim model).
        let true_h = |k: usize| h0 * tau_basis(nc, k, 0) + h1 * tau_basis(nc, k, 1);
        let pilot_idx: [usize; 8] = [0, 6, 12, 18, 24, 30, 36, 42];
        let sigma_v2 = 0.02f32;
        let h_probe = vec![h0, h1];
        let mut tracker = KalmanLagSmoother::new(nc, l, 0.999, sigma_v2, &h_probe);
        // Many confident, noise-free observations: posterior tap variance
        // (noise_at) shrinks well below sigma_v2 as the tracker accumulates
        // evidence -- exactly the scenario that made the old
        // noise_at-based equalize() output overconfident.
        for _ in 0..20 {
            let obs: Vec<(usize, Complex32, f32)> =
                pilot_idx.iter().map(|&k| (k, true_h(k), 1.0)).collect();
            tracker.advance(&obs);
        }
        let tt = tracker.smoothed(19);
        let carrier = 24;
        let posterior_var = tt.noise_at(carrier);
        assert!(
            posterior_var < sigma_v2,
            "expected the posterior tap variance to have shrunk below sigma_v2 \
             after 20 confident observations (setup precondition for this test), \
             got noise_at={posterior_var} sigma_v2={sigma_v2}"
        );

        let h = tt.h_at(carrier);
        let carriers = vec![h * Complex32::new(1.0, 0.0); nc];
        let (_, noise) = tt.equalize(&carriers);
        let expected = sigma_v2 / h.norm_sqr();
        assert!(
            (noise[carrier] - expected).abs() < 1e-6,
            "equalize's noise should be sigma_v2/|H(k)|^2 ({expected}), not the \
             (now much smaller) posterior tap variance, got {}",
            noise[carrier]
        );
    }

    #[test]
    fn per_window_derotation_tracks_drift_better_than_one_fixed_derotation() {
        // A channel whose true coarse-delay reference drifts linearly across the
        // frame (grid units, tau_basis's convention) -- the exact scenario the
        // original single-fixed-derotation path (one coarse_delay reused for
        // every window) can't represent. Compares the AR(1) tracker's own
        // tracking error when fed (A) the raw drifting channel directly
        // (mimicking the original path) against (B) pilots pre-derotated by
        // the TRUE per-window delay (mimicking a perfectly-tracked
        // DriftTracker output -- isolates whether the AR(1) tracker benefits
        // from correct per-window derotation, independent of how well
        // DriftTracker itself estimates it, which drift_tracker.rs tests
        // separately).
        let nc = 48;
        let l = 2;
        let h0 = Complex32::from_polar(1.0, 0.0);
        let h1 = Complex32::from_polar(0.6, -0.7);
        let pilot_idx: [usize; 8] = [0, 6, 12, 18, 24, 30, 36, 42];
        let sigma_v2 = 0.01f32;
        let steps = 20;
        let a = 0.9f32;

        // True bulk delay drifts from 0.0 to 0.6 grid units across the frame.
        let true_tau_at = |t: usize| 0.6 * t as f32 / (steps - 1) as f32;
        let bulk_delay_phase = |k: usize, delay: f32| -> Complex32 {
            let ang = -std::f32::consts::TAU * (k as f32) * delay / nc as f32;
            Complex32::new(ang.cos(), ang.sin())
        };
        let true_static_h = |k: usize| h0 * tau_basis(nc, k, 0) + h1 * tau_basis(nc, k, 1);
        let true_drifting_h =
            |t: usize, k: usize| true_static_h(k) * bulk_delay_phase(k, true_tau_at(t));

        // Path A: fed the raw drifting channel directly (no per-window
        // correction) -- the original single-fixed-derotation failure mode.
        let mut fixed_tracker = KalmanLagSmoother::new(nc, l, a, sigma_v2, &[h0, h1]);
        // Path B: fed pilots pre-derotated by the TRUE per-window delay --
        // reduces to tracking a genuinely static target.
        let mut tracked_tracker = KalmanLagSmoother::new(nc, l, a, sigma_v2, &[h0, h1]);

        for t in 0..steps {
            let obs_fixed: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| (k, true_drifting_h(t, k), 1.0))
                .collect();
            fixed_tracker.advance(&obs_fixed);

            let obs_tracked: Vec<(usize, Complex32, f32)> = pilot_idx
                .iter()
                .map(|&k| {
                    let derotated = true_drifting_h(t, k) * bulk_delay_phase(k, -true_tau_at(t));
                    (k, derotated, 1.0)
                })
                .collect();
            tracked_tracker.advance(&obs_tracked);
        }

        let mut fixed_err_sum = 0.0f32;
        let mut tracked_err_sum = 0.0f32;
        for t in 0..steps {
            let fixed_tt = fixed_tracker.smoothed(t);
            let tracked_tt = tracked_tracker.smoothed(t);
            fixed_err_sum += (0..nc)
                .map(|k| (fixed_tt.h_at(k) - true_drifting_h(t, k)).norm_sqr())
                .sum::<f32>()
                / nc as f32;
            tracked_err_sum += (0..nc)
                .map(|k| (tracked_tt.h_at(k) - true_static_h(k)).norm_sqr())
                .sum::<f32>()
                / nc as f32;
        }

        assert!(
            tracked_err_sum < 0.5 * fixed_err_sum,
            "per-window-derotated tracking should beat one fixed derotation on a \
             drifting-reference channel: tracked_sum={tracked_err_sum} \
             fixed_sum={fixed_err_sum}"
        );
    }

    #[test]
    fn equalize_recovers_known_symbols_on_a_clean_channel() {
        let nc = 48;
        let l = 6;
        let h0 = Complex32::from_polar(1.0, 0.0);
        let h5 = Complex32::from_polar(0.5, 0.5);
        let true_h = two_tap_h(nc, h0, h5);
        let pilot_idx: [usize; 8] = [0, 6, 12, 18, 24, 30, 36, 42];
        let h_probe: Vec<Complex32> = {
            let obs: Vec<(usize, Complex32, f32)> =
                pilot_idx.iter().map(|&k| (k, true_h(k), 1.0)).collect();
            super::super::delay_domain::DelayDomainEstimator::fit(nc, l, &obs)
                .taps()
                .to_vec()
        };
        let mut tracker = KalmanLagSmoother::new(nc, l, 0.999, 1e-6, &h_probe);
        for _ in 0..5 {
            let obs: Vec<(usize, Complex32, f32)> =
                pilot_idx.iter().map(|&k| (k, true_h(k), 1.0)).collect();
            tracker.advance(&obs);
        }
        let tt = tracker.smoothed(2);
        let tx_symbol = Complex32::new(1.0, 0.0);
        let carriers: Vec<Complex32> = (0..nc).map(|k| true_h(k) * tx_symbol).collect();
        let (xhat, _noise) = tt.equalize(&carriers);
        for &x in &xhat {
            assert!((x - tx_symbol).norm() < 0.05, "expected ~1.0+0j, got {x}");
        }
    }

    fn random_complex(rng: &mut StdRng, scale: f32) -> Complex32 {
        Complex32::new(
            rng.random_range(-1.0f32..1.0) * scale,
            rng.random_range(-1.0f32..1.0) * scale,
        )
    }

    fn c_bits(c: Complex32) -> (u32, u32) {
        (c.re.to_bits(), c.im.to_bits())
    }

    /// AC9: the fixed-size-array tracker reproduces the pre-rewrite `Vec`
    /// tracker (`vec_reference`) bit for bit — smoothed taps and covariance,
    /// `h_at`, `noise_at`, `equalize` and `equalize_into` — across requested
    /// tap counts 0 to 10 (clamped to 1 to 8), `nc` 48 and 52, 1 to 25 steps,
    /// 0 to 8 observations per step and `h_probe` lengths 0 to 10.
    #[test]
    fn array_tracker_matches_vec_reference_bit_for_bit() {
        let mut rng = StdRng::seed_from_u64(0xC029_0005);
        let mut checked_steps = 0usize;
        let mut tiny_h_branch_hits = 0usize;
        for case in 0..400 {
            let l_req = rng.random_range(0..=10usize);
            let nc = if rng.random::<bool>() { 48 } else { 52 };
            let steps = rng.random_range(1..=25usize);
            let a = match case % 4 {
                0 => 1.0f32,
                _ => rng.random_range(0.3f32..1.0),
            };
            let sigma_v2 = 10f32.powf(rng.random_range(-10.0f32..1.0));
            // Probe amplitudes span tiny to large, so some trackers sit in
            // `equalize`'s |H|² < 1e-4 branch.
            let probe_scale = 10f32.powf(rng.random_range(-3.0f32..0.5));
            let probe_len = rng.random_range(0..=10usize);
            let h_probe: Vec<Complex32> = (0..probe_len)
                .map(|_| random_complex(&mut rng, probe_scale))
                .collect();
            let reserve = if case % 3 == 0 { 0 } else { steps };
            let mut arr =
                KalmanLagSmoother::with_capacity(nc, l_req, a, sigma_v2, &h_probe, reserve);
            let mut reference =
                vec_reference::KalmanLagSmoother::new(nc, l_req, a, sigma_v2, &h_probe);
            for _ in 0..steps {
                let n_obs = rng.random_range(0..=8usize);
                let obs: Vec<(usize, Complex32, f32)> = (0..n_obs)
                    .map(|_| {
                        (
                            rng.random_range(0..nc),
                            random_complex(&mut rng, probe_scale),
                            rng.random_range(0.0f32..4.0),
                        )
                    })
                    .collect();
                arr.advance(&obs);
                reference.advance(&obs);
            }
            for t in 0..steps {
                let got = arr.smoothed(t);
                let want = reference.smoothed(t);
                let l = got.l;
                assert_eq!(l, want.taps.len(), "case {case} t {t}: tap count");
                assert_eq!(got.nc, want.nc);
                assert_eq!(got.sigma_v2.to_bits(), want.sigma_v2.to_bits());
                for i in 0..l {
                    assert_eq!(
                        c_bits(got.taps[i]),
                        c_bits(want.taps[i]),
                        "case {case} t {t}: tap {i}"
                    );
                }
                assert_eq!(want.cov.len(), l * l);
                for (i, &w) in want.cov.iter().enumerate() {
                    assert_eq!(c_bits(got.cov[i]), c_bits(w), "case {case} t {t}: cov[{i}]");
                }
                for k in 0..nc {
                    assert_eq!(
                        c_bits(got.h_at(k)),
                        c_bits(want.h_at(k)),
                        "case {case} t {t}: h_at({k})"
                    );
                    assert_eq!(
                        got.noise_at(k).to_bits(),
                        want.noise_at(k).to_bits(),
                        "case {case} t {t}: noise_at({k})"
                    );
                    if got.h_at(k).norm_sqr() < 1e-4 {
                        tiny_h_branch_hits += 1;
                    }
                }
                let carriers: Vec<Complex32> =
                    (0..nc).map(|_| random_complex(&mut rng, 2.0)).collect();
                let (gx, gn) = got.equalize(&carriers);
                let (wx, wn) = want.equalize(&carriers);
                assert_eq!(gx.len(), wx.len());
                assert_eq!(gn.len(), wn.len());
                for k in 0..nc {
                    assert_eq!(c_bits(gx[k]), c_bits(wx[k]), "case {case} t {t}: xhat[{k}]");
                    assert_eq!(
                        gn[k].to_bits(),
                        wn[k].to_bits(),
                        "case {case} t {t}: noise[{k}]"
                    );
                }
                // `equalize_into` must clear whatever the buffers held.
                let junk_len = rng.random_range(0..=3 * nc);
                let mut xi = vec![Complex32::new(f32::NAN, -7.0); junk_len];
                let mut ni = vec![-3.5f32; junk_len / 2 + 1];
                got.equalize_into(&carriers, &mut xi, &mut ni);
                assert_eq!(xi.len(), gx.len());
                assert_eq!(ni.len(), gn.len());
                for k in 0..nc {
                    assert_eq!(c_bits(xi[k]), c_bits(gx[k]));
                    assert_eq!(ni[k].to_bits(), gn[k].to_bits());
                }
                checked_steps += 1;
            }
        }
        assert!(
            checked_steps > 1000,
            "too few steps compared: {checked_steps}"
        );
        assert!(
            tiny_h_branch_hits > 0,
            "no case exercised equalize's |H|^2 < 1e-4 branch"
        );
    }
}
