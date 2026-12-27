package pricing

func Add(a int64, b int64) int64 {
	return a + b
}

func Total(n int64) int64 {
	total := int64(0)
	for i := int64(1); i <= n; i++ {
		total += i
	}
	return total
}

func Greet(name string) string {
	return "hello " + name
}

func Classify(x int64) string {
	if x > 0 {
		return "positive"
	}
	if x < 0 {
		return "negative"
	}
	return "zero"
}
