// Tope de tamaño de los IDR. El GamePad rechaza los grandes (los de 29 KB, siempre) y pide otro: con una imagen muy
// cargada (un escritorio lleno de texto, modo mirror) DRC_IDR_QP fijo daba 4-5 IDR por segundo, todos rechazados, y
// nunca se veía nada (2026-12-21). El QP forzado de un IDR se salta el control de tasa de x264, así que el tope va aquí:
// el IDR que se pasa se vuelve a codificar con más QP antes de enviarlo.

#pragma once

#include <cmath>
#include <cstdlib>

namespace drc {

const int kDefaultIdrMaxBytes = 20000;

// DRC_IDR_MAX: bytes máximos de un IDR; 0 lo desactiva. NULL, vacío, negativo o no numérico = kDefaultIdrMaxBytes.
inline int IdrMaxFromEnv(const char* env) {
  if (!env || !env[0]) return kDefaultIdrMaxBytes;
  char* end = nullptr;
  long v = strtol(env, &end, 10);
  if (*end != '\0' || v < 0) return kDefaultIdrMaxBytes;
  return static_cast<int>(v);
}

class IdrCap {
 public:
  IdrCap(int base_qp, int max_bytes) : base_qp_(base_qp), max_(max_bytes), limit_(max_bytes), qp_(base_qp) {}

  bool enabled() const { return base_qp_ > 0 && max_ > 0; }
  int qp() const { return qp_; }
  int limit() const { return limit_; }

  // Antes de codificar un IDR. Tres seguidos a menos de 0,5 s = el mando los está rechazando: baja el tope. Tras 5 s sin
  // pedir ninguno, el tope vuelve a su valor.
  void Begin(long long now_ms) {
    const long long since = last_ms_ < 0 ? -1 : now_ms - last_ms_;
    last_ms_ = now_ms;
    if (since >= 0 && since < 500) {
      if (++streak_ % 3 == 0) {
        limit_ = limit_ * 3 / 4;
        if (limit_ < kFloor) limit_ = max_ < kFloor ? max_ : kFloor;
      }
      return;
    }
    streak_ = 0;
    if (since >= 5000) limit_ = max_;
  }

  // Tamaño del IDR recién codificado. true = no cabe: recodificarlo con qp().
  bool TooBig(int bytes) {
    if (bytes > limit_ && qp_ < kMaxQp) {
      // El tamaño se reduce a la mitad cada ~6 de QP, menos en texto: de ahí el +1.
      qp_ += static_cast<int>(std::ceil(6.0 * std::log2(static_cast<double>(bytes) / limit_))) + 1;
      if (qp_ > kMaxQp) qp_ = kMaxQp;
      return true;
    }
    // Con margen de sobra, el próximo sale con algo más de calidad.
    if (bytes < limit_ / 10 * 7 && qp_ > base_qp_) qp_ -= qp_ - base_qp_ > 1 ? 2 : 1;
    return false;
  }

 private:
  static const int kMaxQp = 51;
  static const int kFloor = 6000;
  int base_qp_, max_, limit_, qp_;
  int streak_ = 0;
  long long last_ms_ = -1;
};

}  // namespace drc
