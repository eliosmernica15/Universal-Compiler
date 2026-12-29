object Calc {
  val Scale: Double = 2.5

  def add(a: Int, b: Int): Int = {
    return a + b
  }

  def fib(n: Int): Int = {
    var a = 0
    var b = 1
    var i = 0
    while (i < n) {
      val next = a + b
      a = b
      b = next
      i += 1
    }
    a
  }

  def area(w: Double, h: Double): Double = w * h * Scale

  def classify(x: Int): Int = {
    if (x > 0) {
      return 1
    } else if (x < 0) {
      return -1
    }
    0
  }

  def sumTo(n: Int): Int = {
    var t = 0
    for (i <- 1 to n) {
      t += i
    }
    t
  }

  def total(n: Int): Int = {
    var sum = 0
    for (i <- 1 until n + 1) {
      sum += i
    }
    sum
  }

  def rem(a: Int, b: Int): Int = a % b

  def run(start: Int, step: Int): Int = add(add(start, step), step)

  def isBig(n: Int): Int = if (n > 100) 1 else 0

  def greet(name: String): String = name

  def shout(name: String): String = name + "!"
}
