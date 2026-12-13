// Recorded local Demo Shop reports. Steps use their own or their parent’s attachment.
const TL_COUPON_REPORTS = {
  "0f5079db": {
    "id": "0f5079db",
    "status": "failed",
    "title": "IOS-COUPON-001",
    "when": "12-11 19:17",
    "dur": "52.1s",
    "by": [
      "message",
      "来源对话"
    ],
    "res": {
      "ios": "p",
      "android": "f"
    },
    "cases": {
      "ios": {
        "title": "IOS-COUPON-001 新用户首单恰好满 50 元减 10 元",
        "key": "coupon-new",
        "dur": "29.0s",
        "steps": [
          {
            "id": "6",
            "title": "读取 Demo Shop 首单券规则",
            "state": "passed",
            "dur": "0.0s"
          },
          {
            "id": "24",
            "title": "新账号登录并将 50 元商品加入购物车",
            "state": "passed",
            "dur": "6.4s"
          },
          {
            "id": "25",
            "title": "核对结算页与后端试算",
            "state": "passed",
            "dur": "1.2s",
            "image": "0f5079db-ios-checkout.png",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "31",
            "title": "后端试算金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "0f5079db-ios-checkout.png",
            "check": {
              "label": "后端试算金额",
              "rule": "COUPON-001",
              "expected": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "actual": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "unit": "分"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "34",
            "title": "iOS 结算商品金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "0f5079db-ios-checkout.png",
            "check": {
              "label": "iOS 结算商品金额",
              "rule": "COUPON-001",
              "expected": "¥50.00",
              "actual": "¥50.00",
              "unit": "元"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "37",
            "title": "iOS 结算首单优惠",
            "state": "passed",
            "dur": "0.0s",
            "image": "0f5079db-ios-checkout.png",
            "check": {
              "label": "iOS 结算首单优惠",
              "rule": "COUPON-001",
              "expected": "¥10.00",
              "actual": "¥10.00",
              "unit": "元"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "40",
            "title": "iOS 结算应付金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "0f5079db-ios-checkout.png",
            "check": {
              "label": "iOS 结算应付金额",
              "rule": "COUPON-001",
              "expected": "¥40.00",
              "actual": "¥40.00",
              "unit": "元"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "43",
            "title": "提交首单并核对订单实付",
            "state": "passed",
            "dur": "1.5s",
            "image": "0f5079db-ios-receipt.png",
            "imageLabel": "iOS 订单结果"
          },
          {
            "id": "45",
            "title": "iOS 订单实付金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "0f5079db-ios-receipt.png",
            "check": {
              "label": "iOS 订单实付金额",
              "rule": "COUPON-001",
              "expected": "¥40.00",
              "actual": "¥40.00",
              "unit": "元"
            },
            "parentId": "43",
            "imageLabel": "iOS 订单结果"
          },
          {
            "id": "55",
            "title": "后端订单金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "0f5079db-ios-receipt.png",
            "check": {
              "label": "后端订单金额",
              "rule": "COUPON-001",
              "expected": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "actual": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "unit": "分"
            },
            "parentId": "43",
            "imageLabel": "iOS 订单结果"
          }
        ]
      },
      "android": {
        "title": "IOS-COUPON-001 新用户首单恰好满 50 元减 10 元",
        "key": "coupon-new",
        "dur": "21.2s",
        "steps": [
          {
            "id": "71",
            "title": "读取 Demo Shop 首单券规则",
            "state": "passed",
            "dur": "0.0s"
          },
          {
            "id": "89",
            "title": "新账号登录并将 50 元商品加入购物车",
            "state": "failed",
            "dur": "15.1s",
            "error": "Error: element (\"android=new UiSelector().resourceId(\"login.phone\")\") still not displayed after 15000ms"
          }
        ]
      }
    }
  },
  "24eb18c0": {
    "id": "24eb18c0",
    "status": "passed",
    "title": "IOS-COUPON-001",
    "when": "12-11 19:19",
    "dur": "32.7s",
    "by": [
      "message",
      "来源对话"
    ],
    "res": {
      "ios": "p",
      "android": "p"
    },
    "cases": {
      "ios": {
        "title": "IOS-COUPON-001 新用户首单恰好满 50 元减 10 元",
        "key": "coupon-new",
        "dur": "21.8s",
        "steps": [
          {
            "id": "6",
            "title": "读取 Demo Shop 首单券规则",
            "state": "passed",
            "dur": "0.0s"
          },
          {
            "id": "24",
            "title": "新账号登录并将 50 元商品加入购物车",
            "state": "passed",
            "dur": "5.1s"
          },
          {
            "id": "25",
            "title": "核对结算页与后端试算",
            "state": "passed",
            "dur": "1.2s",
            "image": "24eb18c0-ios-checkout.png",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "31",
            "title": "后端试算金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-ios-checkout.png",
            "check": {
              "label": "后端试算金额",
              "rule": "COUPON-001",
              "expected": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "actual": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "unit": "分"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "34",
            "title": "iOS 结算商品金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-ios-checkout.png",
            "check": {
              "label": "iOS 结算商品金额",
              "rule": "COUPON-001",
              "expected": "¥50.00",
              "actual": "¥50.00",
              "unit": "元"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "37",
            "title": "iOS 结算首单优惠",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-ios-checkout.png",
            "check": {
              "label": "iOS 结算首单优惠",
              "rule": "COUPON-001",
              "expected": "¥10.00",
              "actual": "¥10.00",
              "unit": "元"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "40",
            "title": "iOS 结算应付金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-ios-checkout.png",
            "check": {
              "label": "iOS 结算应付金额",
              "rule": "COUPON-001",
              "expected": "¥40.00",
              "actual": "¥40.00",
              "unit": "元"
            },
            "parentId": "25",
            "imageLabel": "iOS 结算页"
          },
          {
            "id": "43",
            "title": "提交首单并核对订单实付",
            "state": "passed",
            "dur": "1.4s",
            "image": "24eb18c0-ios-receipt.png",
            "imageLabel": "iOS 订单结果"
          },
          {
            "id": "45",
            "title": "iOS 订单实付金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-ios-receipt.png",
            "check": {
              "label": "iOS 订单实付金额",
              "rule": "COUPON-001",
              "expected": "¥40.00",
              "actual": "¥40.00",
              "unit": "元"
            },
            "parentId": "43",
            "imageLabel": "iOS 订单结果"
          },
          {
            "id": "55",
            "title": "后端订单金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-ios-receipt.png",
            "check": {
              "label": "后端订单金额",
              "rule": "COUPON-001",
              "expected": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "actual": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "unit": "分"
            },
            "parentId": "43",
            "imageLabel": "iOS 订单结果"
          }
        ]
      },
      "android": {
        "title": "IOS-COUPON-001 新用户首单恰好满 50 元减 10 元",
        "key": "coupon-new",
        "dur": "9.5s",
        "steps": [
          {
            "id": "71",
            "title": "读取 Demo Shop 首单券规则",
            "state": "passed",
            "dur": "0.0s"
          },
          {
            "id": "89",
            "title": "新账号登录并将 50 元商品加入购物车",
            "state": "passed",
            "dur": "4.3s"
          },
          {
            "id": "90",
            "title": "核对结算页与后端试算",
            "state": "passed",
            "dur": "1.0s",
            "image": "24eb18c0-android-checkout.png",
            "imageLabel": "Android 结算页"
          },
          {
            "id": "96",
            "title": "后端试算金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-android-checkout.png",
            "check": {
              "label": "后端试算金额",
              "rule": "COUPON-001",
              "expected": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "actual": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "unit": "分"
            },
            "parentId": "90",
            "imageLabel": "Android 结算页"
          },
          {
            "id": "99",
            "title": "Android 结算商品金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-android-checkout.png",
            "check": {
              "label": "Android 结算商品金额",
              "rule": "COUPON-001",
              "expected": "¥50.00",
              "actual": "¥50.00",
              "unit": "元"
            },
            "parentId": "90",
            "imageLabel": "Android 结算页"
          },
          {
            "id": "102",
            "title": "Android 结算首单优惠",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-android-checkout.png",
            "check": {
              "label": "Android 结算首单优惠",
              "rule": "COUPON-001",
              "expected": "¥10.00",
              "actual": "¥10.00",
              "unit": "元"
            },
            "parentId": "90",
            "imageLabel": "Android 结算页"
          },
          {
            "id": "105",
            "title": "Android 结算应付金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-android-checkout.png",
            "check": {
              "label": "Android 结算应付金额",
              "rule": "COUPON-001",
              "expected": "¥40.00",
              "actual": "¥40.00",
              "unit": "元"
            },
            "parentId": "90",
            "imageLabel": "Android 结算页"
          },
          {
            "id": "108",
            "title": "提交首单并核对订单实付",
            "state": "passed",
            "dur": "0.4s",
            "image": "24eb18c0-android-receipt.png",
            "imageLabel": "Android 订单结果"
          },
          {
            "id": "110",
            "title": "Android 订单实付金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-android-receipt.png",
            "check": {
              "label": "Android 订单实付金额",
              "rule": "COUPON-001",
              "expected": "¥40.00",
              "actual": "¥40.00",
              "unit": "元"
            },
            "parentId": "108",
            "imageLabel": "Android 订单结果"
          },
          {
            "id": "120",
            "title": "后端订单金额",
            "state": "passed",
            "dur": "0.0s",
            "image": "24eb18c0-android-receipt.png",
            "check": {
              "label": "后端订单金额",
              "rule": "COUPON-001",
              "expected": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "actual": {
                "subtotalCents": 5000,
                "discountCents": 1000,
                "payableCents": 4000
              },
              "unit": "分"
            },
            "parentId": "108",
            "imageLabel": "Android 订单结果"
          }
        ]
      }
    }
  }
};
