self.__BUILD_MANIFEST = {
  "__rewrites": {
    "afterFiles": [],
    "beforeFiles": [
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/.*"
          }
        ],
        "source": "/docs/:nxtPslug+",
        "destination": "/(.)docs/:nxtPslug+"
      },
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/.*"
          }
        ],
        "source": "/photo/:nxtPid",
        "destination": "/(.)photo/:nxtPid"
      },
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/deep/nested(?:/.*)?"
          }
        ],
        "source": "/photo/:nxtPid",
        "destination": "/deep/nested/(...)photo/:nxtPid"
      },
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/feed(?:/.*)?"
          }
        ],
        "source": "/photo/:nxtPid",
        "destination": "/feed/(..)photo/:nxtPid"
      },
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/feed(?:/.*)?"
          }
        ],
        "source": "/feed/item/:nxtPid",
        "destination": "/feed/(.)item/:nxtPid"
      },
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/shop/cat(?:/.*)?"
          }
        ],
        "source": "/photo/:nxtPid",
        "destination": "/shop/cat/(..)(..)photo/:nxtPid"
      },
      {
        "has": [
          {
            "type": "header",
            "key": "next-url",
            "value": "/team(?:/.*)?"
          }
        ],
        "source": "/team/:nxtImember",
        "destination": "/team/(.):nxtImember"
      }
    ],
    "fallback": []
  },
  "sortedPages": [
    "/_app",
    "/_error"
  ]
};self.__BUILD_MANIFEST_CB && self.__BUILD_MANIFEST_CB()