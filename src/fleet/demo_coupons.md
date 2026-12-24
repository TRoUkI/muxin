# Coupons at checkout

A coupon now comes off **before** tax, as the [tax rules](notes.md) ask. The change is in `applyCoupon()`.

## What changed

1. The discount moves ahead of the tax step
2. Rounding happens *once*, at the end
   - whole cents only
   - never below zero

| Order | Before | After |
|---|--:|--:|
| $100, 10% off, 8% tax | $98.00 | $97.20 |
| $20 gift card with a long description that wraps | $21.60 | $21.60 |

```ts
export function applyCoupon(cart: Cart, coupon: Coupon): Cart {
  const discounted = Math.max(0, cart.subtotal - coupon.amount);
  return { ...cart, total: round(discounted * (1 + cart.taxRate)) };
}
```

> Gift cards aren't coupons: they come off after tax, as before.

- [x] Tests for one coupon
- [ ] Tests for two coupons

See the [guide](https://muxin.dev/docs) for more.
