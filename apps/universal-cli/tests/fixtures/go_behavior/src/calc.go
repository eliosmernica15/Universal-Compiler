package calc

const Scale float64 = 2.5

type Counter struct {
	total int64
	step  int64
}

func (c *Counter) Bump() int64 {
	c.total += c.step
	return c.total
}

func (c *Counter) Reset(value int64) {
	c.total = value
}

func Fib(n int64) int64 {
	var a int64 = 0
	b := int64(1)
	for i := int64(0); i < n; i++ {
		a, b = b, a+b
	}
	return a
}

func Area(w float64, h float64) float64 {
	return w * h * Scale
}

func Classify(n int64) int64 {
	switch n {
	case 1, 2:
		return 10
	case 3:
		return 30
	default:
		return -1
	}
}

func SumTo(n int64) int64 {
	total := int64(0)
	for n > 0 {
		total += n
		n--
	}
	return total
}

func SumList(limit int64) int64 {
	xs := []int64{3, 4, 5}
	total := int64(0)
	for _, x := range xs {
		if x > limit || x == 4 {
			continue
		}
		total += x
	}
	return total
}

func Run(start int64, step int64) int64 {
	c := &Counter{total: start, step: step}
	c.Bump()
	c.Bump()
	return c.Bump()
}

func Mix(a float64, flag bool) float64 {
	if flag && a > 1.0 {
		return a / 2
	} else if !flag {
		return -a
	}
	return a
}

func Mod(a int64, b int64) int64 {
	return a % b
}
